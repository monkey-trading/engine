# Watcher calibration: every table

## Chain limits and costs

Arbitrum One read at block 533297970: base fee 0.020 gwei, Ethereum base fee estimate 0.006 gwei, a transaction's gas limit 32,000,000, the chain's sustained 7,000,000 gas a second, ETH-USD $1,441.43. The largest transaction data the sequencer included was 94,884 bytes.

| What | Transactions | Gas | Of it, data | At today's prices | At 10x | At 100x |
|---|---|---|---|---|---|---|
| range: 1,000 commands of 800 bytes | 10 | 16,637,700 | 778,673 | $0.48 | $4.80 | $47.96 |
| range: 1 MB of 800-byte commands | 12 | 20,785,000 | 972,063 | $0.60 | $5.99 | $59.92 |
| interval: 20 minutes at launch flow | 969 | 1,735,030,000 | 81,096,000 | $50.02 | $500.19 | $5k |
| interval: 20 minutes at 10x flow | 2928 | 5,244,940,000 | 245,149,000 | $151.20 | $2k | $15k |
| checkpoint v2 ECDSA | 1 | 144,311 | 3,017 | $0.00 | $0.04 | $0.42 |
| checkpoint v3 ECDSA | 1 | 237,347 | 3,181 | $0.01 | $0.07 | $0.68 |
| checkpoint v2 hybrid | 1 | 1,875,100 | 5,921 | $0.05 | $0.54 | $5.41 |
| checkpoint v3 hybrid | 1 | 1,968,140 | 6,086 | $0.06 | $0.57 | $5.67 |
| checkpoint v2 ECDSA, measured, without a parent | 1 | 177,580 | 2,673 | $0.01 | $0.05 | $0.51 |
| checkpoint v2 ECDSA, measured, with a parent | 1 | 144,357 | 3,063 | $0.00 | $0.04 | $0.42 |
| checkpoint v2 ECDSA, measured, with a parent | 1 | 144,279 | 3,009 | $0.00 | $0.04 | $0.42 |
| checkpoint v2 ECDSA, measured, with a parent | 1 | 144,311 | 3,017 | $0.00 | $0.04 | $0.42 |

## The window and the cap

Chance no challenge lands within the window, a proof or replay fault, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 1.0e-06 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 5.0e-07 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.15% | 0.15% | 0.14% | 0.12% | 9.9e-04 | 6.2e-04 | 2.7e-04 |
| 2 watchers, one shared provider | 3.2e-04 | 2.9e-04 | 2.2e-04 | 1.4e-04 | 6.1e-05 | 2.3e-05 | 5.0e-06 |
| 3 watchers, one shared provider | 3.0e-04 | 2.8e-04 | 2.1e-04 | 1.3e-04 | 5.7e-05 | 2.2e-05 | 5.0e-06 |
| 2 watchers, a provider each | 3.0e-06 | 2.0e-06 | 1.5e-06 | 1.0e-06 | 1.0e-06 | 5.0e-07 | 5.0e-07 |

Chance no challenge lands within the window, a proof or replay fault, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.14% | 0.13% | 0.13% | 0.11% | 8.1e-04 | 5.4e-04 | 2.2e-04 |
| 2 watchers, one shared provider | 86.70% | 75.88% | 50.11% | 24.15% | 8.21% | 1.82% | 0.28% |
| 3 watchers, one shared provider | 86.64% | 75.81% | 50.05% | 24.11% | 8.19% | 1.81% | 0.28% |
| 2 watchers, a provider each | 0.19% | 0.15% | 8.3e-04 | 3.3e-04 | 1.0e-04 | 0 | 0 |

Chance no challenge lands within the window, a availability fault, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 1.7e-05 | 8.5e-06 | 8.0e-06 | 6.5e-06 | 6.5e-06 | 4.0e-06 | 0 |
| 3 watchers, 3 providers each | 6.5e-06 | 6.5e-06 | 6.5e-06 | 5.0e-06 | 5.0e-06 | 2.5e-06 | 0 |
| 1 watcher, 3 providers | 0.18% | 0.16% | 0.14% | 0.13% | 0.10% | 6.6e-04 | 2.8e-04 |
| 2 watchers, one shared provider | 4.0e-04 | 3.6e-04 | 2.7e-04 | 1.6e-04 | 7.2e-05 | 2.8e-05 | 5.5e-06 |
| 3 watchers, one shared provider | 3.8e-04 | 3.5e-04 | 2.6e-04 | 1.6e-04 | 6.6e-05 | 2.5e-05 | 5.5e-06 |
| 2 watchers, a provider each | 1.7e-05 | 1.1e-05 | 9.5e-06 | 8.0e-06 | 7.5e-06 | 4.0e-06 | 5.0e-07 |

Chance no challenge lands within the window, a availability fault, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 1.0e-05 | 0 | 0 | 0 | 0 | 0 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.17% | 0.14% | 0.13% | 0.11% | 8.4e-04 | 5.6e-04 | 2.2e-04 |
| 2 watchers, one shared provider | 96.60% | 86.70% | 57.16% | 26.99% | 8.84% | 1.90% | 0.29% |
| 3 watchers, one shared provider | 96.56% | 86.64% | 57.07% | 26.99% | 8.84% | 1.90% | 0.28% |
| 2 watchers, a provider each | 0.23% | 0.20% | 0.11% | 4.3e-04 | 1.0e-04 | 0 | 0 |

Chance no challenge lands within the window, a price fault, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 5.6e-04 | 4.7e-04 | 3.1e-04 | 1.6e-04 | 5.9e-05 | 1.5e-05 | 1.5e-06 |
| 3 watchers, 3 providers each | 5.7e-04 | 4.8e-04 | 3.1e-04 | 1.6e-04 | 6.2e-05 | 1.7e-05 | 2.0e-06 |
| 1 watcher, 3 providers | 0.20% | 0.19% | 0.17% | 0.14% | 0.10% | 6.5e-04 | 2.9e-04 |
| 2 watchers, one shared provider | 8.5e-04 | 7.5e-04 | 5.3e-04 | 3.1e-04 | 1.3e-04 | 4.6e-05 | 8.5e-06 |
| 3 watchers, one shared provider | 8.4e-04 | 7.4e-04 | 5.3e-04 | 3.1e-04 | 1.3e-04 | 4.4e-05 | 9.0e-06 |
| 2 watchers, a provider each | 5.4e-04 | 4.6e-04 | 3.1e-04 | 1.6e-04 | 6.2e-05 | 1.5e-05 | 1.5e-06 |

Chance no challenge lands within the window, a price fault, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 4.7e-04 | 4.3e-04 | 3.3e-04 | 1.4e-04 | 5.0e-05 | 4.0e-05 | 1.0e-05 |
| 3 watchers, 3 providers each | 4.7e-04 | 4.2e-04 | 3.3e-04 | 1.4e-04 | 6.0e-05 | 4.0e-05 | 1.0e-05 |
| 1 watcher, 3 providers | 0.21% | 0.20% | 0.18% | 0.15% | 0.12% | 7.8e-04 | 4.0e-04 |
| 2 watchers, one shared provider | 86.70% | 75.87% | 50.13% | 24.16% | 8.21% | 1.82% | 0.28% |
| 3 watchers, one shared provider | 86.63% | 75.83% | 50.10% | 24.15% | 8.20% | 1.82% | 0.28% |
| 2 watchers, a provider each | 0.23% | 0.19% | 0.12% | 7.0e-04 | 1.8e-04 | 2.5e-05 | 0 |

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
| 2 watchers, one shared provider | 5.00% | $548.09 | $0.00 |
| 2 watchers, one shared provider | 10.00% | $1k | $0.00 |
| 2 watchers, one shared provider | 20.00% | $2k | $0.00 |
| 2 watchers, one shared provider | 33.00% | $3k | $0.00 |
| 3 watchers, one shared provider | 5.00% | $559.47 | $0.00 |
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
| interim | $1.00M | False | inf | 165 | $985k |
| interim | $1.00M | False | 32 | 165 | $985k |
| interim | $1.00M | False | 8 | 189 | $985k |
| interim | $1.00M | True | inf | 213 | $965k |
| interim | $1.00M | True | 32 | 261 | $985k |
| interim | $1.00M | True | 8 | 648 | $1.00M |
| interim | $10.00M | False | inf | 298 | $9.87M |
| interim | $10.00M | False | 32 | 444 | $9.98M |
| interim | $10.00M | False | 8 | 1,269 | $9.98M |
| interim | $10.00M | True | inf | 346 | $9.56M |
| interim | $10.00M | True | 32 | 1,614 | $9.99M |
| interim | $10.00M | True | 8 | 6,048 | $10.00M |
| interim | $100.00M | False | inf | 415 | $97.22M |
| interim | $100.00M | False | 32 | 3,147 | $99.98M |
| interim | $100.00M | False | 8 | 12,069 | $99.98M |
| interim | $100.00M | True | inf | 478 | $97.25M |
| interim | $100.00M | True | 32 | 15,102 | $99.98M |
| interim | $100.00M | True | 8 | 60,048 | $100.00M |
| proposed | $100k | False | inf | 24 | $100k |
| proposed | $100k | False | 32 | 24 | $100k |
| proposed | $100k | False | 8 | 24 | $100k |
| proposed | $100k | True | inf | 39 | $100k |
| proposed | $100k | True | 32 | 39 | $100k |
| proposed | $100k | True | 8 | 39 | $100k |
| proposed | $1.00M | False | inf | 102 | $925k |
| proposed | $1.00M | False | 32 | 102 | $925k |
| proposed | $1.00M | False | 8 | 102 | $965k |
| proposed | $1.00M | True | inf | 126 | $975k |
| proposed | $1.00M | True | 32 | 126 | $975k |
| proposed | $1.00M | True | 8 | 126 | $975k |
| proposed | $10.00M | False | inf | 234 | $9.77M |
| proposed | $10.00M | False | 32 | 241 | $9.93M |
| proposed | $10.00M | False | 8 | 449 | $9.96M |
| proposed | $10.00M | True | inf | 258 | $9.81M |
| proposed | $10.00M | True | 32 | 291 | $9.97M |
| proposed | $10.00M | True | 8 | 669 | $9.97M |
| proposed | $100.00M | False | inf | 352 | $97.12M |
| proposed | $100.00M | False | 32 | 1,084 | $99.84M |
| proposed | $100.00M | False | 8 | 3,839 | $99.97M |
| proposed | $100.00M | True | inf | 376 | $97.17M |
| proposed | $100.00M | True | 32 | 1,644 | $99.97M |
| proposed | $100.00M | True | 8 | 6,069 | $99.97M |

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

A watcher's costs a year: $10k for crypto only, $16k for every class.

| Watcher | Faults a year | Watchers racing | Break-even reward a fault | Self-bond at $0.01 a MONKEY |
|---|---|---|---|---|
| crypto only | 0 | 1 | never | never |
| crypto only | 0 | 3 | never | never |
| crypto only | 0 | 10 | never | never |
| crypto only | 0.1 | 1 | $102k | 10,150,000 |
| crypto only | 0.1 | 3 | $304k | 30,450,000 |
| crypto only | 0.1 | 10 | $1.01M | 101,500,000 |
| crypto only | 0.5 | 1 | $20k | 2,030,000 |
| crypto only | 0.5 | 3 | $61k | 6,090,000 |
| crypto only | 0.5 | 10 | $203k | 20,300,000 |
| crypto only | 1 | 1 | $10k | 1,015,000 |
| crypto only | 1 | 3 | $30k | 3,045,000 |
| crypto only | 1 | 10 | $102k | 10,150,000 |
| crypto only | 4 | 1 | $3k | 253,750 |
| crypto only | 4 | 3 | $8k | 761,250 |
| crypto only | 4 | 10 | $25k | 2,537,500 |
| every class | 0 | 1 | never | never |
| every class | 0 | 3 | never | never |
| every class | 0 | 10 | never | never |
| every class | 0.1 | 1 | $156k | 15,550,000 |
| every class | 0.1 | 3 | $466k | 46,650,000 |
| every class | 0.1 | 10 | $1.55M | 155,500,000 |
| every class | 0.5 | 1 | $31k | 3,110,000 |
| every class | 0.5 | 3 | $93k | 9,330,000 |
| every class | 0.5 | 10 | $311k | 31,100,000 |
| every class | 1 | 1 | $16k | 1,555,000 |
| every class | 1 | 3 | $47k | 4,665,000 |
| every class | 1 | 10 | $156k | 15,550,000 |
| every class | 4 | 1 | $4k | 388,750 |
| every class | 4 | 3 | $12k | 1,166,250 |
| every class | 4 | 10 | $39k | 3,887,500 |

## The vote

Staked value at which keeping a false checkpoint costs more than the vault ($75.86M), launch flow, buying the staked value's worth doubling MONKEY's price, MONKEY falling by half:

| Rules | Owner's share | Others voting | Weight to block | Atomistic bribes | Bribes that count the fall |
|---|---|---|---|---|---|
| majority 1/2, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20% | 0 | 30.00% | 30.00% | $50.57B | $991.63M |
| majority 1/2, quorum 20% | 25.00% | 10.00% | 32.50% | $30.34B | $594.98M |
| majority 1/2, quorum 20% | 25.00% | 30.00% | 47.50% | $30.34B | $594.98M |
| majority 1/2, quorum 20% | 51.00% | 10.00% | 55.90% | $174.09M | $174.09M |
| majority 1/2, quorum 20% | 51.00% | 30.00% | 65.70% | $139.37M | $139.37M |
| majority 2/3, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 2/3, quorum 20% | 0 | 30.00% | 15.00% | $75.86B | $1.49B |
| majority 2/3, quorum 20% | 25.00% | 10.00% | 16.25% | $60.69B | $1.19B |
| majority 2/3, quorum 20% | 25.00% | 30.00% | 23.75% | $47.91B | $939.44M |
| majority 2/3, quorum 20% | 51.00% | 10.00% | 27.95% | $29.75B | $583.31M |
| majority 2/3, quorum 20% | 51.00% | 30.00% | 32.85% | $29.75B | $583.31M |
| majority 1/2, quorum 10% | 0 | 10.00% | 10.00% | $151.72B | $2.97B |
| majority 1/2, quorum 10% | 0 | 30.00% | 30.00% | $50.57B | $991.63M |
| majority 1/2, quorum 10% | 25.00% | 10.00% | 32.50% | $30.34B | $594.98M |
| majority 1/2, quorum 10% | 25.00% | 30.00% | 47.50% | $30.34B | $594.98M |
| majority 1/2, quorum 10% | 51.00% | 10.00% | 55.90% | $174.09M | $174.09M |
| majority 1/2, quorum 10% | 51.00% | 30.00% | 65.70% | $139.37M | $139.37M |
| majority 1/2, quorum 30% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 30% | 0 | 30.00% | 30.00% | $50.57B | $991.63M |
| majority 1/2, quorum 30% | 25.00% | 10.00% | 32.50% | $30.34B | $594.98M |
| majority 1/2, quorum 30% | 25.00% | 30.00% | 47.50% | $30.34B | $594.98M |
| majority 1/2, quorum 30% | 51.00% | 10.00% | 55.90% | $174.09M | $174.09M |
| majority 1/2, quorum 30% | 51.00% | 30.00% | 65.70% | $139.37M | $139.37M |
| majority 1/2, quorum 20%, slash 25% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20%, slash 25% | 0 | 30.00% | 30.00% | $20.23B | $963.30M |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 10.00% | 32.50% | $12.14B | $577.98M |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 30.00% | 47.50% | $12.14B | $577.98M |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 10.00% | 55.90% | $174.09M | $174.09M |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 30.00% | 65.70% | $139.37M | $139.37M |

Staked value at which keeping a false checkpoint costs more than the vault ($484.10M), 10x flow, buying the staked value's worth doubling MONKEY's price, MONKEY falling by half:

| Rules | Owner's share | Others voting | Weight to block | Atomistic bribes | Bribes that count the fall |
|---|---|---|---|---|---|
| majority 1/2, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20% | 0 | 30.00% | 30.00% | $322.73B | $6.33B |
| majority 1/2, quorum 20% | 25.00% | 10.00% | 32.50% | $193.64B | $3.80B |
| majority 1/2, quorum 20% | 25.00% | 30.00% | 47.50% | $193.64B | $3.80B |
| majority 1/2, quorum 20% | 51.00% | 10.00% | 55.90% | $1.11B | $1.11B |
| majority 1/2, quorum 20% | 51.00% | 30.00% | 65.70% | $889.36M | $889.36M |
| majority 2/3, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 2/3, quorum 20% | 0 | 30.00% | 15.00% | $484.10B | $9.49B |
| majority 2/3, quorum 20% | 25.00% | 10.00% | 16.25% | $387.28B | $7.59B |
| majority 2/3, quorum 20% | 25.00% | 30.00% | 23.75% | $305.75B | $6.00B |
| majority 2/3, quorum 20% | 51.00% | 10.00% | 27.95% | $189.84B | $3.72B |
| majority 2/3, quorum 20% | 51.00% | 30.00% | 32.85% | $189.84B | $3.72B |
| majority 1/2, quorum 10% | 0 | 10.00% | 10.00% | $968.20B | $18.98B |
| majority 1/2, quorum 10% | 0 | 30.00% | 30.00% | $322.73B | $6.33B |
| majority 1/2, quorum 10% | 25.00% | 10.00% | 32.50% | $193.64B | $3.80B |
| majority 1/2, quorum 10% | 25.00% | 30.00% | 47.50% | $193.64B | $3.80B |
| majority 1/2, quorum 10% | 51.00% | 10.00% | 55.90% | $1.11B | $1.11B |
| majority 1/2, quorum 10% | 51.00% | 30.00% | 65.70% | $889.36M | $889.36M |
| majority 1/2, quorum 30% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 30% | 0 | 30.00% | 30.00% | $322.73B | $6.33B |
| majority 1/2, quorum 30% | 25.00% | 10.00% | 32.50% | $193.64B | $3.80B |
| majority 1/2, quorum 30% | 25.00% | 30.00% | 47.50% | $193.64B | $3.80B |
| majority 1/2, quorum 30% | 51.00% | 10.00% | 55.90% | $1.11B | $1.11B |
| majority 1/2, quorum 30% | 51.00% | 30.00% | 65.70% | $889.36M | $889.36M |
| majority 1/2, quorum 20%, slash 25% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20%, slash 25% | 0 | 30.00% | 30.00% | $129.09B | $6.15B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 10.00% | 32.50% | $77.46B | $3.69B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 30.00% | 47.50% | $77.46B | $3.69B |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 10.00% | 55.90% | $1.11B | $1.11B |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 30.00% | 65.70% | $889.36M | $889.36M |


## Price tolerances

Each vantage point's distance from the node's logged quotes, in bps, over every recorded hour:

| Vantage point | Market | Source | Quotes | Exact | No view | Median | 99th | 99.9th | 99.99th | Largest |
|---|---|---|---|---|---|---|---|---|---|---|
| local | BTC | coinbase | 74,713 | 41.97% | 19.03% | 0.01 | 0.78 | 3.0 | 3.57 | 8.25 |
| local | BTC | index | 65,737 | 0 | 0 | 0.13 | 2.17 | 3.85 | 5.01 | 5.63 |
| local | BTC | kraken | 94,092 | 43.55% | 24.17% | 0.01 | 1.19 | 2.2 | 2.94 | 3.18 |
| local | ETH | coinbase | 166,302 | 40.99% | 18.40% | 0.01 | 0.77 | 2.63 | 3.67 | 8.41 |
| local | ETH | index | 400,263 | 0 | 0 | 0.28 | 2.01 | 3.14 | 5.18 | 8.09 |
| local | ETH | kraken | 381,151 | 49.56% | 15.56% | 0.01 | 0.56 | 1.4 | 4.39 | 4.98 |
| local | SOL | coinbase | 48,542 | 48.78% | 21.54% | 0.01 | 1.77 | 3.53 | 13.24 | 15.88 |
| local | SOL | index | 43,600 | 0 | 0 | 0.44 | 3.09 | 9.19 | 14.12 | 17.09 |
| local | SOL | kraken | 60,461 | 48.48% | 27.86% | 0.01 | 0.89 | 2.66 | 5.31 | 5.31 |
| ovh | BTC | coinbase | 74,713 | 44.12% | 13.05% | 0.01 | 0.74 | 1.68 | 4.74 | 8.4 |
| ovh | BTC | index | 65,789 | 0 | 0 | 0.12 | 2.2 | 3.83 | 4.94 | 5.63 |
| ovh | BTC | kraken | 94,092 | 43.12% | 25.05% | 0.01 | 1.16 | 2.09 | 2.94 | 3.18 |
| ovh | ETH | coinbase | 166,302 | 43.64% | 12.94% | 0.01 | 0.7 | 1.74 | 3.77 | 9.79 |
| ovh | ETH | index | 399,890 | 0 | 0 | 0.28 | 2.01 | 3.14 | 4.98 | 7.81 |
| ovh | ETH | kraken | 381,151 | 49.53% | 15.76% | 0.01 | 0.56 | 1.19 | 2.05 | 3.19 |
| ovh | SOL | coinbase | 48,542 | 53.38% | 15.50% | 0.01 | 1.76 | 3.53 | 15.0 | 17.54 |
| ovh | SOL | index | 43,427 | 0 | 0 | 0.44 | 3.08 | 7.93 | 13.68 | 15.34 |
| ovh | SOL | kraken | 60,461 | 48.32% | 28.44% | 0.01 | 0.88 | 1.77 | 2.65 | 3.51 |

Each rule's honest distance outside the published trade range, in bps, and the windows with no trade:

| Market | Source | Rule | Quotes | Empty | 99.99th outside | Largest outside | Median room | 99th room |
|---|---|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 66,475 | 0 | 0.15 | 0.19 | 6.92 | 16.51 |
| BTC | coinbase | trades±10s | 66,475 | 0 | 0.21 | 0.29 | 3.52 | 9.9 |
| BTC | coinbase | trades±1s | 66,475 | 3.3e-04 | 0.75 | 2.65 | 0.87 | 4.25 |
| BTC | coinbase | trades±2s | 66,475 | 1.5e-04 | 0.41 | 1.99 | 1.32 | 5.39 |
| BTC | coinbase | trades±30s | 66,475 | 0 | 0.06 | 0.15 | 6.68 | 14.6 |
| BTC | coinbase | trades±5s | 66,475 | 0 | 0.21 | 0.29 | 2.36 | 8.06 |
| BTC | kraken | Kraken's published candle 1m | 83,978 | 48.52% | 3.97 | 4.01 | 6.64 | 17.3 |
| BTC | kraken | candle 1m | 83,978 | 0 | 2.01 | 2.03 | 6.3 | 16.38 |
| BTC | kraken | trades±10s | 83,978 | 0 | 1.01 | 1.33 | 3.31 | 9.29 |
| BTC | kraken | trades±1s | 83,978 | 7.02% | 4.13 | 4.36 | 0.95 | 5.14 |
| BTC | kraken | trades±2s | 83,978 | 1.34% | 3.18 | 4.11 | 1.3 | 6.08 |
| BTC | kraken | trades±30s | 83,978 | 0 | 0.85 | 0.88 | 6.08 | 14.68 |
| BTC | kraken | trades±5s | 83,978 | 2.7e-04 | 1.2 | 1.73 | 2.2 | 7.44 |
| ETH | coinbase | candle 1m | 148,039 | 0 | 1.6 | 2.98 | 7.28 | 20.62 |
| ETH | coinbase | trades±10s | 148,039 | 0 | 1.6 | 1.87 | 3.68 | 13.09 |
| ETH | coinbase | trades±1s | 148,039 | 12.58% | 3.56 | 5.2 | 0.87 | 3.93 |
| ETH | coinbase | trades±2s | 148,039 | 2.45% | 3.3 | 3.96 | 1.35 | 5.83 |
| ETH | coinbase | trades±30s | 148,039 | 0 | 1.15 | 1.56 | 7.07 | 17.86 |
| ETH | coinbase | trades±5s | 148,039 | 2.9e-04 | 1.94 | 2.29 | 2.44 | 9.88 |
| ETH | kraken | Kraken's published candle 1m | 357,361 | 42.96% | 4.67 | 5.15 | 7.43 | 17.34 |
| ETH | kraken | candle 1m | 357,361 | 0 | 3.95 | 4.34 | 6.82 | 21.79 |
| ETH | kraken | trades±10s | 357,361 | 0.33% | 5.24 | 5.97 | 3.17 | 10.98 |
| ETH | kraken | trades±1s | 357,361 | 46.86% | 5.99 | 6.65 | 0.77 | 4.77 |
| ETH | kraken | trades±2s | 357,361 | 23.09% | 6.02 | 6.65 | 0.97 | 5.89 |
| ETH | kraken | trades±30s | 357,361 | 0 | 3.84 | 4.32 | 6.62 | 17.17 |
| ETH | kraken | trades±5s | 357,361 | 3.22% | 7.31 | 8.21 | 1.84 | 8.14 |
| SOL | coinbase | candle 1m | 42,479 | 0 | 2.65 | 2.65 | 8.83 | 23.87 |
| SOL | coinbase | trades±10s | 42,479 | 0 | 2.65 | 2.65 | 4.41 | 14.92 |
| SOL | coinbase | trades±1s | 42,479 | 13.38% | 6.17 | 7.03 | 1.76 | 6.15 |
| SOL | coinbase | trades±2s | 42,479 | 3.00% | 5.28 | 6.16 | 2.63 | 7.07 |
| SOL | coinbase | trades±30s | 42,479 | 0 | 2.65 | 2.65 | 8.79 | 19.39 |
| SOL | coinbase | trades±5s | 42,479 | 8.7e-04 | 2.65 | 4.41 | 3.51 | 11.39 |
| SOL | kraken | Kraken's published candle 1m | 53,033 | 48.11% | 6.15 | 6.15 | 8.75 | 20.2 |
| SOL | kraken | candle 1m | 53,033 | 0 | 6.14 | 6.15 | 7.9 | 20.18 |
| SOL | kraken | trades±10s | 53,033 | 0.18% | 6.15 | 6.17 | 3.53 | 14.06 |
| SOL | kraken | trades±1s | 53,033 | 52.11% | 7.03 | 7.03 | 0.89 | 9.69 |
| SOL | kraken | trades±2s | 53,033 | 28.16% | 7.95 | 7.95 | 0.89 | 10.53 |
| SOL | kraken | trades±30s | 53,033 | 0 | 4.42 | 5.28 | 7.9 | 18.41 |
| SOL | kraken | trades±5s | 53,033 | 4.46% | 9.67 | 9.67 | 2.64 | 12.26 |

Proposal: {"crypto": 7.0, "crypto_room_bps": 11.41, "crypto_rule": "trades\u00b110s"}

## A skew inside the tolerance

| Tolerance | Flow | Class | Skew | Skimming clients a day | Own round trips a day | At stress level 2 |
|---|---|---|---|---|---|---|
| interim | launch | crypto | 25.00 bps | $43.90M | $21.56M | $5.42M |
| interim | launch | fx | 5.00 bps | $24k | $0.00 | $0.00 |
| interim | launch | index | 10.00 bps | $3.55M | $658k | $0.00 |
| interim | launch | commodity | 10.00 bps | $1.59M | $0.00 | $0.00 |
| interim | launch | equity | 10.00 bps | $183k | $0.00 | $0.00 |
| proposed per-quote rule | launch | crypto | 11.41 bps | $20.04M | $8.64M | $0.00 |
| proposed per-quote rule | launch | fx | 5.00 bps | $24k | $0.00 | $0.00 |
| proposed per-quote rule | launch | index | 10.00 bps | $3.55M | $658k | $0.00 |
| proposed per-quote rule | launch | commodity | 10.00 bps | $1.59M | $0.00 | $0.00 |
| proposed per-quote rule | launch | equity | 10.00 bps | $183k | $0.00 | $0.00 |
| hourly fill test | launch | crypto | 1.25 bps | $1.53M | $0.00 | $0.00 |
| hourly fill test | launch | fx | 5.00 bps | $24k | $0.00 | $0.00 |
| hourly fill test | launch | index | 10.00 bps | $3.55M | $6.63M | $0.00 |
| hourly fill test | launch | commodity | 10.00 bps | $1.59M | $0.00 | $0.00 |
| hourly fill test | launch | equity | 10.00 bps | $183k | $0.00 | $0.00 |
| interim | 10x | crypto | 25.00 bps | $439.01M | $21.56M | $5.42M |
| interim | 10x | fx | 5.00 bps | $236k | $0.00 | $0.00 |
| interim | 10x | index | 10.00 bps | $35.45M | $658k | $0.00 |
| interim | 10x | commodity | 10.00 bps | $15.88M | $0.00 | $0.00 |
| interim | 10x | equity | 10.00 bps | $1.83M | $0.00 | $0.00 |
| proposed per-quote rule | 10x | crypto | 11.41 bps | $200.37M | $8.64M | $0.00 |
| proposed per-quote rule | 10x | fx | 5.00 bps | $236k | $0.00 | $0.00 |
| proposed per-quote rule | 10x | index | 10.00 bps | $35.45M | $658k | $0.00 |
| proposed per-quote rule | 10x | commodity | 10.00 bps | $15.88M | $0.00 | $0.00 |
| proposed per-quote rule | 10x | equity | 10.00 bps | $1.83M | $0.00 | $0.00 |
| hourly fill test | 10x | crypto | 1.25 bps | $15.31M | $0.00 | $0.00 |
| hourly fill test | 10x | fx | 5.00 bps | $236k | $0.00 | $0.00 |
| hourly fill test | 10x | index | 10.00 bps | $35.45M | $6.63M | $0.00 |
| hourly fill test | 10x | commodity | 10.00 bps | $15.88M | $0.00 | $0.00 |
| hourly fill test | 10x | equity | 10.00 bps | $1.83M | $0.00 | $0.00 |
