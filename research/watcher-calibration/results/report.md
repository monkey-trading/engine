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
| checkpoint v2 hybrid | 1 | 1,841,490 | 5,921 | $0.05 | $0.53 | $5.31 |
| checkpoint v3 hybrid | 1 | 1,934,520 | 6,086 | $0.06 | $0.56 | $5.58 |
| checkpoint v2 ECDSA, measured, without a parent | 1 | 177,580 | 2,673 | $0.01 | $0.05 | $0.51 |
| checkpoint v2 ECDSA, measured, with a parent | 1 | 144,357 | 3,063 | $0.00 | $0.04 | $0.42 |
| checkpoint v2 ECDSA, measured, with a parent | 1 | 144,279 | 3,009 | $0.00 | $0.04 | $0.42 |
| checkpoint v2 ECDSA, measured, with a parent | 1 | 144,311 | 3,017 | $0.00 | $0.04 | $0.42 |

## The window and the cap

Chance no challenge lands within the window, a proof or replay fault, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 3.0e-06 | 2.0e-06 | 2.0e-06 | 1.5e-06 | 1.0e-06 | 0 | 0 |
| 3 watchers, 3 providers each | 1.0e-06 | 1.0e-06 | 1.0e-06 | 5.0e-07 | 5.0e-07 | 0 | 0 |
| 1 watcher, 3 providers | 0.15% | 0.15% | 0.14% | 0.13% | 0.10% | 6.6e-04 | 3.1e-04 |
| 2 watchers, one shared provider | 3.3e-04 | 2.9e-04 | 2.1e-04 | 1.3e-04 | 6.5e-05 | 2.8e-05 | 7.5e-06 |
| 3 watchers, one shared provider | 3.3e-04 | 2.9e-04 | 2.1e-04 | 1.3e-04 | 6.4e-05 | 2.8e-05 | 7.5e-06 |
| 2 watchers, a provider each | 3.5e-06 | 2.5e-06 | 2.5e-06 | 2.0e-06 | 1.0e-06 | 0 | 0 |

Chance no challenge lands within the window, a proof or replay fault, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.16% | 0.15% | 0.14% | 0.13% | 0.10% | 7.1e-04 | 3.0e-04 |
| 2 watchers, one shared provider | 86.95% | 75.83% | 50.14% | 24.37% | 8.16% | 1.91% | 0.33% |
| 3 watchers, one shared provider | 86.89% | 75.76% | 50.10% | 24.36% | 8.16% | 1.91% | 0.33% |
| 2 watchers, a provider each | 0.13% | 0.12% | 7.0e-04 | 2.8e-04 | 2.5e-05 | 0 | 0 |

Chance no challenge lands within the window, an availability fault, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 2.1e-05 | 1.3e-05 | 1.2e-05 | 9.0e-06 | 9.0e-06 | 2.5e-06 | 0 |
| 3 watchers, 3 providers each | 1.1e-05 | 1.1e-05 | 1.1e-05 | 8.0e-06 | 8.0e-06 | 2.5e-06 | 0 |
| 1 watcher, 3 providers | 0.18% | 0.16% | 0.15% | 0.13% | 0.11% | 6.9e-04 | 3.2e-04 |
| 2 watchers, one shared provider | 4.1e-04 | 3.7e-04 | 2.6e-04 | 1.5e-04 | 8.1e-05 | 3.1e-05 | 7.5e-06 |
| 3 watchers, one shared provider | 4.0e-04 | 3.7e-04 | 2.6e-04 | 1.5e-04 | 7.9e-05 | 3.1e-05 | 7.5e-06 |
| 2 watchers, a provider each | 2.2e-05 | 1.4e-05 | 1.3e-05 | 9.5e-06 | 9.0e-06 | 2.5e-06 | 0 |

Chance no challenge lands within the window, an availability fault, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.19% | 0.16% | 0.15% | 0.13% | 0.11% | 7.2e-04 | 3.2e-04 |
| 2 watchers, one shared provider | 96.60% | 86.94% | 57.14% | 27.14% | 8.86% | 1.98% | 0.34% |
| 3 watchers, one shared provider | 96.56% | 86.88% | 57.12% | 27.12% | 8.85% | 1.98% | 0.34% |
| 2 watchers, a provider each | 0.19% | 0.14% | 9.0e-04 | 4.0e-04 | 5.0e-05 | 0 | 0 |

Chance no challenge lands within the window, a price fault, the watchers sharing one market data path, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 5.5e-04 | 4.7e-04 | 3.1e-04 | 1.6e-04 | 5.9e-05 | 1.7e-05 | 2.5e-06 |
| 3 watchers, 3 providers each | 5.4e-04 | 4.7e-04 | 3.1e-04 | 1.5e-04 | 5.8e-05 | 1.7e-05 | 2.5e-06 |
| 1 watcher, 3 providers | 0.21% | 0.19% | 0.17% | 0.14% | 0.11% | 6.8e-04 | 3.2e-04 |
| 2 watchers, one shared provider | 8.7e-04 | 7.6e-04 | 5.2e-04 | 2.8e-04 | 1.2e-04 | 4.4e-05 | 1.0e-05 |
| 3 watchers, one shared provider | 8.7e-04 | 7.5e-04 | 5.2e-04 | 2.8e-04 | 1.2e-04 | 4.4e-05 | 1.0e-05 |
| 2 watchers, a provider each | 5.5e-04 | 4.7e-04 | 3.1e-04 | 1.6e-04 | 5.9e-05 | 1.7e-05 | 2.5e-06 |

Chance no challenge lands within the window, a price fault, the watchers sharing one market data path, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 5.8e-04 | 5.2e-04 | 2.9e-04 | 7.0e-05 | 5.0e-05 | 1.0e-05 | 0 |
| 3 watchers, 3 providers each | 5.8e-04 | 5.2e-04 | 2.9e-04 | 7.0e-05 | 5.0e-05 | 1.0e-05 | 0 |
| 1 watcher, 3 providers | 0.22% | 0.21% | 0.17% | 0.14% | 0.11% | 7.2e-04 | 3.0e-04 |
| 2 watchers, one shared provider | 86.95% | 75.84% | 50.16% | 24.37% | 8.16% | 1.91% | 0.33% |
| 3 watchers, one shared provider | 86.89% | 75.78% | 50.12% | 24.36% | 8.16% | 1.91% | 0.33% |
| 2 watchers, a provider each | 0.19% | 0.17% | 0.10% | 3.3e-04 | 5.0e-05 | 0 | 0 |

Chance no challenge lands within the window, a price fault, the watchers sharing one market data path, attack as the shared market data's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 76.30% | 61.81% | 34.26% | 13.66% | 3.63% | 0.60% | 8.0e-04 |
| 3 watchers, 3 providers each | 76.22% | 61.76% | 34.23% | 13.64% | 3.63% | 0.60% | 8.0e-04 |
| 1 watcher, 3 providers | 76.48% | 61.99% | 34.38% | 13.78% | 3.73% | 0.66% | 0.11% |
| 2 watchers, one shared provider | 76.31% | 61.84% | 34.28% | 13.67% | 3.64% | 0.61% | 8.0e-04 |
| 3 watchers, one shared provider | 76.24% | 61.78% | 34.26% | 13.66% | 3.64% | 0.61% | 8.0e-04 |
| 2 watchers, a provider each | 76.30% | 61.81% | 34.26% | 13.66% | 3.63% | 0.60% | 8.0e-04 |

Chance no challenge lands within the window, a price fault, each watcher on a market data path of its own, attack at a random time, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 5.0e-06 | 3.0e-06 | 2.5e-06 | 2.0e-06 | 1.5e-06 | 0 | 0 |
| 3 watchers, 3 providers each | 1.0e-06 | 1.0e-06 | 1.0e-06 | 5.0e-07 | 5.0e-07 | 0 | 0 |
| 1 watcher, 3 providers | 0.21% | 0.19% | 0.17% | 0.14% | 0.11% | 6.8e-04 | 3.2e-04 |
| 2 watchers, one shared provider | 3.3e-04 | 2.9e-04 | 2.1e-04 | 1.3e-04 | 6.6e-05 | 2.8e-05 | 7.5e-06 |
| 3 watchers, one shared provider | 3.3e-04 | 2.9e-04 | 2.1e-04 | 1.3e-04 | 6.4e-05 | 2.8e-05 | 7.5e-06 |
| 2 watchers, a provider each | 6.5e-06 | 4.0e-06 | 3.0e-06 | 2.5e-06 | 1.5e-06 | 0 | 0 |

Chance no challenge lands within the window, a price fault, each watcher on a market data path of its own, attack as a provider's outage starts, launch flow:

| Watchers | 10 min | 15 min | 30 min | 60 min | 120 min | 240 min | 480 min |
|---|---|---|---|---|---|---|---|
| 2 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 3 watchers, 3 providers each | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 1 watcher, 3 providers | 0.22% | 0.20% | 0.17% | 0.14% | 0.11% | 7.2e-04 | 3.0e-04 |
| 2 watchers, one shared provider | 86.95% | 75.83% | 50.14% | 24.37% | 8.16% | 1.91% | 0.33% |
| 3 watchers, one shared provider | 86.89% | 75.76% | 50.10% | 24.36% | 8.16% | 1.91% | 0.33% |
| 2 watchers, a provider each | 0.19% | 0.16% | 8.5e-04 | 3.3e-04 | 2.5e-05 | 0 | 0 |

Mean take and the 99.9th percentile take per attack at a 60-minute window, launch vault:

| Watchers | Cap | Mean take | 99.9th percentile |
|---|---|---|---|
| 2 watchers, 3 providers each | 5.00% | $5.69 | $0.00 |
| 2 watchers, 3 providers each | 10.00% | $11.38 | $0.00 |
| 2 watchers, 3 providers each | 20.00% | $22.76 | $0.00 |
| 2 watchers, 3 providers each | 33.00% | $37.55 | $0.00 |
| 3 watchers, 3 providers each | 5.00% | $1.90 | $0.00 |
| 3 watchers, 3 providers each | 10.00% | $3.79 | $0.00 |
| 3 watchers, 3 providers each | 20.00% | $7.59 | $0.00 |
| 3 watchers, 3 providers each | 33.00% | $12.52 | $0.00 |
| 1 watcher, 3 providers | 5.00% | $7k | $3.79M |
| 1 watcher, 3 providers | 10.00% | $12k | $7.59M |
| 1 watcher, 3 providers | 20.00% | $21k | $15.17M |
| 1 watcher, 3 providers | 33.00% | $34k | $25.03M |
| 2 watchers, one shared provider | 5.00% | $479.81 | $0.00 |
| 2 watchers, one shared provider | 10.00% | $959.63 | $0.00 |
| 2 watchers, one shared provider | 20.00% | $2k | $0.00 |
| 2 watchers, one shared provider | 33.00% | $3k | $0.00 |
| 3 watchers, one shared provider | 5.00% | $476.02 | $0.00 |
| 3 watchers, one shared provider | 10.00% | $952.04 | $0.00 |
| 3 watchers, one shared provider | 20.00% | $2k | $0.00 |
| 3 watchers, one shared provider | 33.00% | $3k | $0.00 |
| 2 watchers, a provider each | 5.00% | $7.59 | $0.00 |
| 2 watchers, a provider each | 10.00% | $15.17 | $0.00 |
| 2 watchers, a provider each | 20.00% | $30.34 | $0.00 |
| 2 watchers, a provider each | 33.00% | $50.07 | $0.00 |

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
| price | low | 10.00% | $16.35M | $2k | $76k | $25k |
| replay | low | 10.00% | $10.27M | $882.81 | $47k | $25k |
| availability | low | 25.00% | $10k | $0.00 | $118.06 | $5k |
| price | low | 25.00% | $16.35M | $2k | $189k | $25k |
| replay | low | 25.00% | $10.27M | $882.81 | $119k | $25k |
| availability | low | 50.00% | $10k | $0.00 | $236.11 | $5k |
| price | low | 50.00% | $16.35M | $2k | $378k | $25k |
| replay | low | 50.00% | $10.27M | $882.81 | $237k | $25k |
| availability | high | 10.00% | $10k | $0.00 | $380.56 | $5k |
| price | high | 10.00% | $16.35M | $2k | $609k | $25k |
| replay | high | 10.00% | $10.27M | $882.81 | $382k | $25k |
| availability | high | 25.00% | $10k | $0.00 | $951.39 | $5k |
| price | high | 25.00% | $16.35M | $2k | $1.52M | $25k |
| replay | high | 25.00% | $10.27M | $882.81 | $956k | $25k |
| availability | high | 50.00% | $10k | $0.00 | $2k | $5k |
| price | high | 50.00% | $16.35M | $2k | $3.04M | $25k |
| replay | high | 50.00% | $10.27M | $882.81 | $1.91M | $25k |

The longest hold a griefer buys, each kind's bond doubling after every loss:

| Bonds | Budget | Every price vote inconclusive | Largest multiple | Hours held | Spent |
|---|---|---|---|---|---|
| interim | $100k | False | inf | 63 | $100k |
| interim | $100k | False | 32 | 63 | $100k |
| interim | $100k | False | 8 | 63 | $100k |
| interim | $100k | False | 4 | 63 | $100k |
| interim | $100k | False | 2 | 63 | $100k |
| interim | $100k | True | inf | 111 | $100k |
| interim | $100k | True | 32 | 111 | $100k |
| interim | $100k | True | 8 | 111 | $100k |
| interim | $100k | True | 4 | 144 | $100k |
| interim | $100k | True | 2 | 240 | $100k |
| interim | $1.00M | False | inf | 165 | $985k |
| interim | $1.00M | False | 32 | 165 | $985k |
| interim | $1.00M | False | 8 | 189 | $985k |
| interim | $1.00M | False | 4 | 279 | $1.00M |
| interim | $1.00M | False | 2 | 495 | $1.00M |
| interim | $1.00M | True | inf | 213 | $965k |
| interim | $1.00M | True | 32 | 261 | $985k |
| interim | $1.00M | True | 8 | 648 | $1.00M |
| interim | $1.00M | True | 4 | 1,224 | $1.00M |
| interim | $1.00M | True | 2 | 2,400 | $1.00M |
| interim | $10.00M | False | inf | 298 | $9.87M |
| interim | $10.00M | False | 32 | 444 | $9.98M |
| interim | $10.00M | False | 8 | 1,269 | $9.98M |
| interim | $10.00M | False | 4 | 2,451 | $10.00M |
| interim | $10.00M | False | 2 | 4,833 | $10.00M |
| interim | $10.00M | True | inf | 346 | $9.56M |
| interim | $10.00M | True | 32 | 1,614 | $9.99M |
| interim | $10.00M | True | 8 | 6,048 | $10.00M |
| interim | $10.00M | True | 4 | 12,024 | $10.00M |
| interim | $10.00M | True | 2 | 24,000 | $10.00M |
| interim | $100.00M | False | inf | 415 | $97.22M |
| interim | $100.00M | False | 32 | 3,160 | $99.98M |
| interim | $100.00M | False | 8 | 12,118 | $99.98M |
| interim | $100.00M | False | 4 | 24,128 | $99.98M |
| interim | $100.00M | False | 2 | 48,202 | $100.00M |
| interim | $100.00M | True | inf | 478 | $97.25M |
| interim | $100.00M | True | 32 | 15,107 | $99.97M |
| interim | $100.00M | True | 8 | 60,048 | $100.00M |
| interim | $100.00M | True | 4 | 120,024 | $100.00M |
| interim | $100.00M | True | 2 | 240,000 | $100.00M |
| proposed | $100k | False | inf | 24 | $100k |
| proposed | $100k | False | 32 | 24 | $100k |
| proposed | $100k | False | 8 | 24 | $100k |
| proposed | $100k | False | 4 | 24 | $100k |
| proposed | $100k | False | 2 | 24 | $100k |
| proposed | $100k | True | inf | 24 | $95k |
| proposed | $100k | True | 32 | 24 | $95k |
| proposed | $100k | True | 8 | 24 | $95k |
| proposed | $100k | True | 4 | 24 | $95k |
| proposed | $100k | True | 2 | 24 | $95k |
| proposed | $1.00M | False | inf | 102 | $925k |
| proposed | $1.00M | False | 32 | 102 | $925k |
| proposed | $1.00M | False | 8 | 102 | $965k |
| proposed | $1.00M | False | 4 | 108 | $985k |
| proposed | $1.00M | False | 2 | 160 | $995k |
| proposed | $1.00M | True | inf | 117 | $985k |
| proposed | $1.00M | True | 32 | 117 | $985k |
| proposed | $1.00M | True | 8 | 117 | $985k |
| proposed | $1.00M | True | 4 | 123 | $995k |
| proposed | $1.00M | True | 2 | 169 | $995k |
| proposed | $10.00M | False | inf | 234 | $9.77M |
| proposed | $10.00M | False | 32 | 241 | $9.93M |
| proposed | $10.00M | False | 8 | 449 | $9.96M |
| proposed | $10.00M | False | 4 | 786 | $9.98M |
| proposed | $10.00M | False | 2 | 1,534 | $9.99M |
| proposed | $10.00M | True | inf | 235 | $9.46M |
| proposed | $10.00M | True | 32 | 250 | $9.95M |
| proposed | $10.00M | True | 8 | 458 | $9.98M |
| proposed | $10.00M | True | 4 | 801 | $9.99M |
| proposed | $10.00M | True | 2 | 1,549 | $9.99M |
| proposed | $100.00M | False | inf | 352 | $97.12M |
| proposed | $100.00M | False | 32 | 1,093 | $99.84M |
| proposed | $100.00M | False | 8 | 3,883 | $99.97M |
| proposed | $100.00M | False | 4 | 7,656 | $99.98M |
| proposed | $100.00M | False | 2 | 15,254 | $100.00M |
| proposed | $100.00M | True | inf | 367 | $97.14M |
| proposed | $100.00M | True | 32 | 1,108 | $99.86M |
| proposed | $100.00M | True | 8 | 3,899 | $99.98M |
| proposed | $100.00M | True | 4 | 7,701 | $100.00M |
| proposed | $100.00M | True | 2 | 15,315 | $100.00M |
| proposed bonds, 20% forfeit | $100k | False | inf | 24 | $100k |
| proposed bonds, 20% forfeit | $100k | False | 32 | 24 | $100k |
| proposed bonds, 20% forfeit | $100k | False | 8 | 24 | $100k |
| proposed bonds, 20% forfeit | $100k | False | 4 | 24 | $100k |
| proposed bonds, 20% forfeit | $100k | False | 2 | 24 | $100k |
| proposed bonds, 20% forfeit | $100k | True | inf | 48 | $95k |
| proposed bonds, 20% forfeit | $100k | True | 32 | 48 | $95k |
| proposed bonds, 20% forfeit | $100k | True | 8 | 48 | $95k |
| proposed bonds, 20% forfeit | $100k | True | 4 | 48 | $95k |
| proposed bonds, 20% forfeit | $100k | True | 2 | 72 | $100k |
| proposed bonds, 20% forfeit | $1.00M | False | inf | 102 | $925k |
| proposed bonds, 20% forfeit | $1.00M | False | 32 | 102 | $925k |
| proposed bonds, 20% forfeit | $1.00M | False | 8 | 102 | $965k |
| proposed bonds, 20% forfeit | $1.00M | False | 4 | 108 | $985k |
| proposed bonds, 20% forfeit | $1.00M | False | 2 | 160 | $995k |
| proposed bonds, 20% forfeit | $1.00M | True | inf | 165 | $985k |
| proposed bonds, 20% forfeit | $1.00M | True | 32 | 165 | $985k |
| proposed bonds, 20% forfeit | $1.00M | True | 8 | 207 | $995k |
| proposed bonds, 20% forfeit | $1.00M | True | 4 | 327 | $995k |
| proposed bonds, 20% forfeit | $1.00M | True | 2 | 600 | $995k |
| proposed bonds, 20% forfeit | $10.00M | False | inf | 234 | $9.77M |
| proposed bonds, 20% forfeit | $10.00M | False | 32 | 241 | $9.93M |
| proposed bonds, 20% forfeit | $10.00M | False | 8 | 449 | $9.96M |
| proposed bonds, 20% forfeit | $10.00M | False | 4 | 786 | $9.98M |
| proposed bonds, 20% forfeit | $10.00M | False | 2 | 1,534 | $9.99M |
| proposed bonds, 20% forfeit | $10.00M | True | inf | 283 | $9.53M |
| proposed bonds, 20% forfeit | $10.00M | True | 32 | 501 | $9.96M |
| proposed bonds, 20% forfeit | $10.00M | True | 8 | 1,557 | $9.99M |
| proposed bonds, 20% forfeit | $10.00M | True | 4 | 3,027 | $9.99M |
| proposed bonds, 20% forfeit | $10.00M | True | 2 | 6,000 | $9.99M |
| proposed bonds, 20% forfeit | $100.00M | False | inf | 352 | $97.12M |
| proposed bonds, 20% forfeit | $100.00M | False | 32 | 1,093 | $99.84M |
| proposed bonds, 20% forfeit | $100.00M | False | 8 | 3,883 | $99.97M |
| proposed bonds, 20% forfeit | $100.00M | False | 4 | 7,656 | $99.98M |
| proposed bonds, 20% forfeit | $100.00M | False | 2 | 15,254 | $100.00M |
| proposed bonds, 20% forfeit | $100.00M | True | inf | 415 | $97.20M |
| proposed bonds, 20% forfeit | $100.00M | True | 32 | 3,876 | $99.97M |
| proposed bonds, 20% forfeit | $100.00M | True | 8 | 15,054 | $99.98M |
| proposed bonds, 20% forfeit | $100.00M | True | 4 | 30,024 | $100.00M |
| proposed bonds, 20% forfeit | $100.00M | True | 2 | 60,000 | $100.00M |

What raising a kind's bond costs before an attack:

| Bonds | Kind | Multiple | Cost | Bond an honest challenger then posts |
|---|---|---|---|---|
| interim | availability | 2 | $5k | $10k |
| interim | availability | 4 | $15k | $20k |
| interim | availability | 8 | $35k | $40k |
| interim | availability | 32 | $155k | $160k |
| interim | availability | 128 | $635k | $640k |
| interim | availability | 1024 | $5.12M | $5.12M |
| interim | price | 2 | $5k | $50k |
| interim | price | 4 | $15k | $100k |
| interim | price | 8 | $35k | $200k |
| interim | price | 32 | $155k | $800k |
| interim | price | 128 | $635k | $3.20M |
| interim | price | 1024 | $5.12M | $25.60M |
| interim | replay | 2 | $25k | $50k |
| interim | replay | 4 | $75k | $100k |
| interim | replay | 8 | $175k | $200k |
| interim | replay | 32 | $775k | $800k |
| interim | replay | 128 | $3.17M | $3.20M |
| interim | replay | 1024 | $25.57M | $25.60M |
| proposed | availability | 2 | $5k | $10k |
| proposed | availability | 4 | $15k | $20k |
| proposed | availability | 8 | $35k | $40k |
| proposed | availability | 32 | $155k | $160k |
| proposed | availability | 128 | $635k | $640k |
| proposed | availability | 1024 | $5.12M | $5.12M |
| proposed | price | 2 | $80k | $200k |
| proposed | price | 4 | $240k | $400k |
| proposed | price | 8 | $560k | $800k |
| proposed | price | 32 | $2.48M | $3.20M |
| proposed | price | 128 | $10.16M | $12.80M |
| proposed | price | 1024 | $81.84M | $102.40M |
| proposed | replay | 2 | $50k | $100k |
| proposed | replay | 4 | $150k | $200k |
| proposed | replay | 8 | $350k | $400k |
| proposed | replay | 32 | $1.55M | $1.60M |
| proposed | replay | 128 | $6.35M | $6.40M |
| proposed | replay | 1024 | $51.15M | $51.20M |
| proposed bonds, 20% forfeit | availability | 2 | $5k | $10k |
| proposed bonds, 20% forfeit | availability | 4 | $15k | $20k |
| proposed bonds, 20% forfeit | availability | 8 | $35k | $40k |
| proposed bonds, 20% forfeit | availability | 32 | $155k | $160k |
| proposed bonds, 20% forfeit | availability | 128 | $635k | $640k |
| proposed bonds, 20% forfeit | availability | 1024 | $5.12M | $5.12M |
| proposed bonds, 20% forfeit | price | 2 | $20k | $200k |
| proposed bonds, 20% forfeit | price | 4 | $60k | $400k |
| proposed bonds, 20% forfeit | price | 8 | $140k | $800k |
| proposed bonds, 20% forfeit | price | 32 | $620k | $3.20M |
| proposed bonds, 20% forfeit | price | 128 | $2.54M | $12.80M |
| proposed bonds, 20% forfeit | price | 1024 | $20.46M | $102.40M |
| proposed bonds, 20% forfeit | replay | 2 | $50k | $100k |
| proposed bonds, 20% forfeit | replay | 4 | $150k | $200k |
| proposed bonds, 20% forfeit | replay | 8 | $350k | $400k |
| proposed bonds, 20% forfeit | replay | 32 | $1.55M | $1.60M |
| proposed bonds, 20% forfeit | replay | 128 | $6.35M | $6.40M |
| proposed bonds, 20% forfeit | replay | 1024 | $51.15M | $51.20M |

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
| majority 1/2, quorum 20% | 0 | 30.00% | 30.00% | never | $1.52B |
| majority 1/2, quorum 20% | 25.00% | 10.00% | 32.50% | $30.34B | $595.21M |
| majority 1/2, quorum 20% | 25.00% | 30.00% | 47.50% | $30.34B | $595.21M |
| majority 1/2, quorum 20% | 51.00% | 10.00% | 55.90% | $5.02B | $291.66M |
| majority 1/2, quorum 20% | 51.00% | 30.00% | 65.70% | $5.02B | $291.66M |
| majority 2/3, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 2/3, quorum 20% | 0 | 30.00% | 15.00% | never | $1.52B |
| majority 2/3, quorum 20% | 25.00% | 10.00% | 16.25% | $60.69B | $1.19B |
| majority 2/3, quorum 20% | 25.00% | 30.00% | 23.75% | $47.91B | $939.44M |
| majority 2/3, quorum 20% | 51.00% | 10.00% | 27.95% | $29.75B | $583.54M |
| majority 2/3, quorum 20% | 51.00% | 30.00% | 32.85% | $29.75B | $583.54M |
| majority 1/2, quorum 10% | 0 | 10.00% | 10.00% | never | never |
| majority 1/2, quorum 10% | 0 | 30.00% | 30.00% | never | $991.63M |
| majority 1/2, quorum 10% | 25.00% | 10.00% | 32.50% | $30.34B | $595.21M |
| majority 1/2, quorum 10% | 25.00% | 30.00% | 47.50% | $30.34B | $595.21M |
| majority 1/2, quorum 10% | 51.00% | 10.00% | 55.90% | $5.02B | $291.66M |
| majority 1/2, quorum 10% | 51.00% | 30.00% | 65.70% | $5.02B | $291.66M |
| majority 1/2, quorum 30% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 30% | 0 | 30.00% | 30.00% | never | never |
| majority 1/2, quorum 30% | 25.00% | 10.00% | 32.50% | never | $6.07B |
| majority 1/2, quorum 30% | 25.00% | 30.00% | 47.50% | never | $866.97M |
| majority 1/2, quorum 30% | 51.00% | 10.00% | 55.90% | $5.02B | $291.66M |
| majority 1/2, quorum 30% | 51.00% | 30.00% | 65.70% | $5.02B | $291.66M |
| majority 1/2, quorum 20%, slash 25% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20%, slash 25% | 0 | 30.00% | 30.00% | never | $1.52B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 10.00% | 32.50% | $12.14B | $579.36M |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 30.00% | 47.50% | $12.14B | $579.36M |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 10.00% | 55.90% | $3.38B | $283.65M |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 30.00% | 65.70% | $3.38B | $283.65M |

Staked value at which keeping a false checkpoint costs more than the vault ($484.10M), 10x flow, buying the staked value's worth doubling MONKEY's price, MONKEY falling by half:

| Rules | Owner's share | Others voting | Weight to block | Atomistic bribes | Bribes that count the fall |
|---|---|---|---|---|---|
| majority 1/2, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20% | 0 | 30.00% | 30.00% | never | $9.68B |
| majority 1/2, quorum 20% | 25.00% | 10.00% | 32.50% | $193.64B | $3.80B |
| majority 1/2, quorum 20% | 25.00% | 30.00% | 47.50% | $193.64B | $3.80B |
| majority 1/2, quorum 20% | 51.00% | 10.00% | 55.90% | $32.06B | $1.86B |
| majority 1/2, quorum 20% | 51.00% | 30.00% | 65.70% | $32.06B | $1.86B |
| majority 2/3, quorum 20% | 0 | 10.00% | 0 | never | never |
| majority 2/3, quorum 20% | 0 | 30.00% | 15.00% | never | $9.68B |
| majority 2/3, quorum 20% | 25.00% | 10.00% | 16.25% | $387.28B | $7.60B |
| majority 2/3, quorum 20% | 25.00% | 30.00% | 23.75% | $305.75B | $6.00B |
| majority 2/3, quorum 20% | 51.00% | 10.00% | 27.95% | $189.84B | $3.72B |
| majority 2/3, quorum 20% | 51.00% | 30.00% | 32.85% | $189.84B | $3.72B |
| majority 1/2, quorum 10% | 0 | 10.00% | 10.00% | never | never |
| majority 1/2, quorum 10% | 0 | 30.00% | 30.00% | never | $6.33B |
| majority 1/2, quorum 10% | 25.00% | 10.00% | 32.50% | $193.64B | $3.80B |
| majority 1/2, quorum 10% | 25.00% | 30.00% | 47.50% | $193.64B | $3.80B |
| majority 1/2, quorum 10% | 51.00% | 10.00% | 55.90% | $32.06B | $1.86B |
| majority 1/2, quorum 10% | 51.00% | 30.00% | 65.70% | $32.06B | $1.86B |
| majority 1/2, quorum 30% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 30% | 0 | 30.00% | 30.00% | never | never |
| majority 1/2, quorum 30% | 25.00% | 10.00% | 32.50% | never | $38.73B |
| majority 1/2, quorum 30% | 25.00% | 30.00% | 47.50% | never | $5.53B |
| majority 1/2, quorum 30% | 51.00% | 10.00% | 55.90% | $32.06B | $1.86B |
| majority 1/2, quorum 30% | 51.00% | 30.00% | 65.70% | $32.06B | $1.86B |
| majority 1/2, quorum 20%, slash 25% | 0 | 10.00% | 0 | never | never |
| majority 1/2, quorum 20%, slash 25% | 0 | 30.00% | 30.00% | never | $9.68B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 10.00% | 32.50% | $77.46B | $3.70B |
| majority 1/2, quorum 20%, slash 25% | 25.00% | 30.00% | 47.50% | $77.46B | $3.70B |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 10.00% | 55.90% | $21.56B | $1.81B |
| majority 1/2, quorum 20%, slash 25% | 51.00% | 30.00% | 65.70% | $21.56B | $1.81B |


## Price tolerances

Each vantage point's distance from the node's logged quotes, in bps, over every recorded hour:

| Vantage point | Market | Source | Quotes | Exact | No view | Median | 99th | 99.9th | 99.99th | Largest |
|---|---|---|---|---|---|---|---|---|---|---|
| local | BTC | coinbase | 94,752 | 47.49% | 13.67% | 0.01 | 0.71 | 2.99 | 3.59 | 8.25 |
| local | BTC | index | 113,895 | 0 | 0 | 0.08 | 2.12 | 4.01 | 5.85 | 6.58 |
| local | BTC | kraken | 120,228 | 47.96% | 15.77% | 0.01 | 1.14 | 2.06 | 2.9 | 3.18 |
| local | ETH | coinbase | 212,271 | 46.61% | 13.21% | 0.01 | 0.7 | 2.32 | 3.7 | 8.41 |
| local | ETH | index | 515,385 | 0 | 0 | 0.26 | 2.04 | 3.33 | 6.6 | 8.5 |
| local | ETH | kraken | 448,898 | 50.91% | 12.97% | 0.01 | 0.59 | 1.4 | 4.39 | 4.98 |
| local | SOL | coinbase | 64,862 | 54.59% | 15.62% | 0.01 | 1.76 | 3.52 | 12.3 | 15.88 |
| local | SOL | index | 78,340 | 0 | 0 | 0.01 | 3.08 | 10.06 | 15.34 | 17.09 |
| local | SOL | kraken | 79,076 | 56.26% | 18.30% | 0.01 | 0.88 | 2.63 | 5.31 | 5.31 |
| ovh | BTC | coinbase | 94,752 | 46.64% | 11.33% | 0.01 | 0.71 | 1.62 | 4.55 | 8.4 |
| ovh | BTC | index | 113,095 | 0 | 0 | 0.08 | 2.15 | 3.91 | 5.68 | 6.4 |
| ovh | BTC | kraken | 120,228 | 47.38% | 16.87% | 0.01 | 1.12 | 1.95 | 2.9 | 3.18 |
| ovh | ETH | coinbase | 212,271 | 45.70% | 10.93% | 0.01 | 0.7 | 1.68 | 3.77 | 9.79 |
| ovh | ETH | index | 512,526 | 0 | 0 | 0.26 | 2.04 | 3.35 | 6.62 | 8.38 |
| ovh | ETH | kraken | 448,898 | 50.66% | 13.50% | 0.01 | 0.56 | 1.19 | 1.77 | 3.19 |
| ovh | SOL | coinbase | 64,862 | 56.24% | 13.45% | 0.01 | 1.76 | 3.52 | 14.91 | 17.54 |
| ovh | SOL | index | 77,643 | 0 | 0 | 0.01 | 3.08 | 9.22 | 15.34 | 16.21 |
| ovh | SOL | kraken | 79,076 | 55.72% | 19.12% | 0.01 | 0.88 | 1.77 | 2.65 | 3.51 |

Each rule's honest distance outside the published trade range, in bps, and the windows with no trade:

| Market | Source | Rule | Quotes | Empty | 99.99th outside | Largest outside | Median room | 99th room |
|---|---|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 92,406 | 0 | 0.13 | 0.19 | 6.35 | 15.75 |
| BTC | coinbase | trades±10s | 92,406 | 0 | 0.19 | 0.29 | 3.21 | 9.89 |
| BTC | coinbase | trades±1s | 92,406 | 2.4e-04 | 0.71 | 2.65 | 0.77 | 4.11 |
| BTC | coinbase | trades±2s | 92,406 | 1.1e-04 | 0.29 | 1.99 | 1.21 | 5.32 |
| BTC | coinbase | trades±30s | 92,406 | 0 | 0.04 | 0.15 | 6.23 | 14.31 |
| BTC | coinbase | trades±5s | 92,406 | 0 | 0.21 | 0.29 | 2.15 | 7.76 |
| BTC | kraken | Kraken's published candle 1m | 117,630 | 63.24% | 3.97 | 4.01 | 6.64 | 17.3 |
| BTC | kraken | candle 1m | 117,630 | 0 | 1.86 | 2.03 | 5.81 | 15.81 |
| BTC | kraken | trades±10s | 117,630 | 0 | 0.97 | 1.33 | 2.95 | 9.1 |
| BTC | kraken | trades±1s | 117,630 | 9.02% | 4.13 | 4.36 | 0.83 | 5.16 |
| BTC | kraken | trades±2s | 117,630 | 1.96% | 3.18 | 4.11 | 1.15 | 6.27 |
| BTC | kraken | trades±30s | 117,630 | 0 | 0.83 | 0.88 | 5.69 | 14.34 |
| BTC | kraken | trades±5s | 117,630 | 2.5e-04 | 1.81 | 2.63 | 1.96 | 7.55 |
| ETH | coinbase | candle 1m | 207,978 | 0 | 1.56 | 2.98 | 6.76 | 19.87 |
| ETH | coinbase | trades±10s | 207,978 | 0 | 1.7 | 2.18 | 3.36 | 12.59 |
| ETH | coinbase | trades±1s | 207,978 | 14.12% | 3.16 | 5.2 | 0.81 | 3.85 |
| ETH | coinbase | trades±2s | 207,978 | 2.97% | 3.23 | 3.96 | 1.22 | 5.48 |
| ETH | coinbase | trades±30s | 207,978 | 0 | 1.11 | 1.56 | 6.54 | 16.87 |
| ETH | coinbase | trades±5s | 207,978 | 5.8e-04 | 3.22 | 4.29 | 2.22 | 9.18 |
| ETH | kraken | Kraken's published candle 1m | 433,725 | 53.01% | 4.67 | 5.15 | 7.43 | 17.34 |
| ETH | kraken | candle 1m | 433,725 | 0 | 5.2 | 6.31 | 6.4 | 21.33 |
| ETH | kraken | trades±10s | 433,725 | 0.31% | 5.04 | 5.97 | 2.96 | 10.8 |
| ETH | kraken | trades±1s | 433,725 | 47.33% | 6.4 | 6.68 | 0.73 | 4.75 |
| ETH | kraken | trades±2s | 433,725 | 23.91% | 6.23 | 6.68 | 0.94 | 5.92 |
| ETH | kraken | trades±30s | 433,725 | 0 | 3.77 | 4.32 | 6.23 | 16.7 |
| ETH | kraken | trades±5s | 433,725 | 3.39% | 7.17 | 8.21 | 1.71 | 8.18 |
| SOL | coinbase | candle 1m | 62,743 | 0 | 2.65 | 2.65 | 7.95 | 25.42 |
| SOL | coinbase | trades±10s | 62,743 | 0 | 2.65 | 2.65 | 4.4 | 15.01 |
| SOL | coinbase | trades±1s | 62,743 | 15.73% | 6.17 | 7.03 | 1.76 | 6.15 |
| SOL | coinbase | trades±2s | 62,743 | 3.98% | 4.42 | 6.16 | 2.63 | 7.9 |
| SOL | coinbase | trades±30s | 62,743 | 0 | 2.65 | 2.65 | 7.92 | 23.71 |
| SOL | coinbase | trades±5s | 62,743 | 0.14% | 3.51 | 4.41 | 2.65 | 11.43 |
| SOL | kraken | Kraken's published candle 1m | 76,715 | 64.13% | 6.15 | 6.15 | 8.75 | 20.2 |
| SOL | kraken | candle 1m | 76,715 | 0 | 6.13 | 6.15 | 7.07 | 22.07 |
| SOL | kraken | trades±10s | 76,715 | 0.17% | 6.15 | 6.17 | 3.52 | 14.92 |
| SOL | kraken | trades±1s | 76,715 | 52.45% | 7.03 | 7.03 | 0.89 | 10.51 |
| SOL | kraken | trades±2s | 76,715 | 28.58% | 7.95 | 7.95 | 0.89 | 10.53 |
| SOL | kraken | trades±30s | 76,715 | 0 | 4.4 | 5.28 | 7.06 | 19.42 |
| SOL | kraken | trades±5s | 76,715 | 4.28% | 8.81 | 9.67 | 2.63 | 12.29 |

The same in the calm hours:

| Market | Source | Rule | Quotes | Empty | Largest outside | Median room |
|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 25,931 | 0 | 0.15 | 4.93 |
| BTC | coinbase | trades±10s | 25,931 | 0 | 0.15 | 2.59 |
| BTC | coinbase | trades±1s | 25,931 | 0 | 0.32 | 0.53 |
| BTC | coinbase | trades±2s | 25,931 | 0 | 0.25 | 0.93 |
| BTC | coinbase | trades±30s | 25,931 | 0 | 0.15 | 5.0 |
| BTC | coinbase | trades±5s | 25,931 | 0 | 0.21 | 1.68 |
| BTC | kraken | Kraken's published candle 1m | 33,652 | 100.00% | nan | nan |
| BTC | kraken | candle 1m | 33,652 | 0 | 1.86 | 4.43 |
| BTC | kraken | trades±10s | 33,652 | 0 | 0.83 | 2.31 |
| BTC | kraken | trades±1s | 33,652 | 13.99% | 3.37 | 0.55 |
| BTC | kraken | trades±2s | 33,652 | 3.49% | 2.63 | 0.79 |
| BTC | kraken | trades±30s | 33,652 | 0 | 0.83 | 4.66 |
| BTC | kraken | trades±5s | 33,652 | 1.8e-04 | 2.63 | 1.45 |
| ETH | coinbase | candle 1m | 59,939 | 0 | 1.56 | 5.22 |
| ETH | coinbase | trades±10s | 59,939 | 0 | 2.18 | 2.67 |
| ETH | coinbase | trades±1s | 59,939 | 17.93% | 2.46 | 0.7 |
| ETH | coinbase | trades±2s | 59,939 | 4.26% | 2.8 | 1.01 |
| ETH | coinbase | trades±30s | 59,939 | 0 | 0.9 | 5.19 |
| ETH | coinbase | trades±5s | 59,939 | 0.13% | 4.29 | 1.77 |
| ETH | kraken | Kraken's published candle 1m | 76,364 | 100.00% | nan | nan |
| ETH | kraken | candle 1m | 76,364 | 0 | 6.31 | 4.47 |
| ETH | kraken | trades±10s | 76,364 | 0.26% | 4.47 | 2.15 |
| ETH | kraken | trades±1s | 76,364 | 49.56% | 6.68 | 0.59 |
| ETH | kraken | trades±2s | 76,364 | 27.78% | 6.68 | 0.77 |
| ETH | kraken | trades±30s | 76,364 | 0 | 2.26 | 4.67 |
| ETH | kraken | trades±5s | 76,364 | 4.21% | 6.31 | 1.32 |
| SOL | coinbase | candle 1m | 20,264 | 0 | 2.64 | 7.89 |
| SOL | coinbase | trades±10s | 20,264 | 0 | 2.63 | 4.39 |
| SOL | coinbase | trades±1s | 20,264 | 20.67% | 4.4 | 1.76 |
| SOL | coinbase | trades±2s | 20,264 | 6.04% | 4.4 | 1.76 |
| SOL | coinbase | trades±30s | 20,264 | 0 | 1.76 | 7.02 |
| SOL | coinbase | trades±5s | 20,264 | 0.25% | 3.51 | 2.64 |
| SOL | kraken | Kraken's published candle 1m | 23,682 | 100.00% | nan | nan |
| SOL | kraken | candle 1m | 23,682 | 0 | 6.13 | 6.15 |
| SOL | kraken | trades±10s | 23,682 | 0.13% | 6.14 | 2.64 |
| SOL | kraken | trades±1s | 23,682 | 53.20% | 5.27 | 0.88 |
| SOL | kraken | trades±2s | 23,682 | 29.52% | 6.15 | 0.88 |
| SOL | kraken | trades±30s | 23,682 | 0 | 4.39 | 6.14 |
| SOL | kraken | trades±5s | 23,682 | 3.90% | 6.15 | 1.76 |

The longest each venue went without a published trade, over every fetched hour:

| Market | Venue | Hours | Longest gap |
|---|---|---|---|
| BTC-USD | coinbase | 3 | 6.1 s |
| BTC-USD | kraken | 3 | 11.6 s |
| ETH-USD | coinbase | 3 | 12.5 s |
| ETH-USD | kraken | 3 | 32.4 s |
| SOL-USD | coinbase | 3 | 15.8 s |
| SOL-USD | kraken | 3 | 30.2 s |

Proposal: {"crypto": 7.0, "crypto_room_bps": 11.4, "crypto_rule": "trades\u00b110s"}

## A skew inside the tolerance

| Rule | Flow | Class | Skew on client fills | Skimming clients a day | Skew on own fills | Own fills a day, net of diluting | At stress level 2 |
|---|---|---|---|---|---|---|---|
| interim | launch | crypto | 25.00 bps | $43.90M | 25.00 bps | $125.98M | $39.62M |
| interim | launch | fx | 5.00 bps | $24k | 5.00 bps | $0.00 | $0.00 |
| interim | launch | index | 10.00 bps | $3.55M | 10.00 bps | $13.65M | $0.00 |
| interim | launch | commodity | 10.00 bps | $1.59M | 10.00 bps | $0.00 | $0.00 |
| interim | launch | equity | 10.00 bps | $183k | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | launch | crypto | 11.40 bps | $20.02M | 11.40 bps | $50.42M | $0.00 |
| proposed per-quote rule | launch | fx | 5.00 bps | $24k | 5.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | launch | index | 10.00 bps | $3.55M | 10.00 bps | $13.65M | $0.00 |
| proposed per-quote rule | launch | commodity | 10.00 bps | $1.59M | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | launch | equity | 10.00 bps | $183k | 10.00 bps | $0.00 | $0.00 |
| hourly size test | launch | crypto | joint | $2.95M | joint | $5.31M | $0.00 |
| hourly size test | launch | fx | 5.00 bps | $24k | 5.00 bps | $0.00 | $0.00 |
| hourly size test | launch | index | 10.00 bps | $3.55M | 10.00 bps | $41.93M | $0.00 |
| hourly size test | launch | commodity | 10.00 bps | $1.59M | 10.00 bps | $2.50M | $0.00 |
| hourly size test | launch | equity | 10.00 bps | $183k | 10.00 bps | $0.00 | $0.00 |
| interim | 10x | crypto | 25.00 bps | $439.01M | 25.00 bps | $125.98M | $39.62M |
| interim | 10x | fx | 5.00 bps | $236k | 5.00 bps | $0.00 | $0.00 |
| interim | 10x | index | 10.00 bps | $35.45M | 10.00 bps | $13.65M | $0.00 |
| interim | 10x | commodity | 10.00 bps | $15.88M | 10.00 bps | $0.00 | $0.00 |
| interim | 10x | equity | 10.00 bps | $1.83M | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | 10x | crypto | 11.40 bps | $200.19M | 11.40 bps | $50.42M | $0.00 |
| proposed per-quote rule | 10x | fx | 5.00 bps | $236k | 5.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | 10x | index | 10.00 bps | $35.45M | 10.00 bps | $13.65M | $0.00 |
| proposed per-quote rule | 10x | commodity | 10.00 bps | $15.88M | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | 10x | equity | 10.00 bps | $1.83M | 10.00 bps | $0.00 | $0.00 |
| hourly size test | 10x | crypto | joint | $29.52M | joint | $5.04M | $0.00 |
| hourly size test | 10x | fx | 5.00 bps | $236k | 5.00 bps | $0.00 | $0.00 |
| hourly size test | 10x | index | 10.00 bps | $35.45M | 10.00 bps | $41.93M | $0.00 |
| hourly size test | 10x | commodity | 10.00 bps | $15.88M | 10.00 bps | $2.50M | $0.00 |
| hourly size test | 10x | equity | 10.00 bps | $1.83M | 10.00 bps | $0.00 | $0.00 |

Under the hourly size test, by crypto market at the proposed bounds: whether the bound binds, a fill at the first spread's skew raising the mean size past the headroom so that diluting costs something, and the hour the signer chooses:

| Flow | Market | Headroom | Rise at the first spread | Binds | Round trips pay | Client skew | Own skew | Own notional an hour | Diluting skew | Diluting notional an hour | Diluting cost a day | Skimming clients a day | Own fills a day, net |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| launch | BTC-USD | 0.66 bps | 1.09 bps | True | False | 1.50 bps | 0.00 bps | $0.00 | 0.61 bps | $5.24M | $17k | $1.80M | -$17k |
| launch | ETH-USD | 0.72 bps | 1.82 bps | True | False | 1.75 bps | 0.00 bps | $0.00 | 0.51 bps | $1.93M | $12k | $942k | -$12k |
| launch | SOL-USD | 1.18 bps | 0.80 bps | False | True | 11.40 bps | 11.40 bps | $1.29B | 2.00 bps | $30.02B | $0.00 | $211k | $5.33M |
| 10x | BTC-USD | 0.66 bps | 1.09 bps | True | False | 1.50 bps | 0.00 bps | $0.00 | 0.61 bps | $52.44M | $175k | $17.99M | -$175k |
| 10x | ETH-USD | 0.72 bps | 1.82 bps | True | False | 1.75 bps | 0.00 bps | $0.00 | 0.51 bps | $19.28M | $115k | $9.42M | -$115k |
| 10x | SOL-USD | 1.18 bps | 0.80 bps | False | True | 11.40 bps | 11.40 bps | $1.29B | 2.00 bps | $31.61B | $0.00 | $2.11M | $5.33M |
