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
| local | BTC | coinbase | 11,072,548 | 60.06% | 0.12% | 0.01 | 0.66 | 1.95 | 5.47 | 30.85 |
| local | BTC | index | 24,721,477 | 0 | 0 | 0.07 | 3.09 | 7.62 | 15.66 | 48.65 |
| local | BTC | kraken | 15,342,968 | 61.68% | 0.17% | 0.01 | 1.04 | 2.04 | 3.81 | 23.93 |
| local | ETH | coinbase | 15,709,942 | 55.58% | 0.18% | 0.01 | 0.87 | 2.16 | 5.45 | 45.27 |
| local | ETH | index | 45,846,360 | 0 | 0 | 0.2 | 2.96 | 7.34 | 17.33 | 61.74 |
| local | ETH | kraken | 31,725,929 | 59.73% | 0.20% | 0.01 | 0.69 | 1.64 | 3.79 | inf |
| local | SOL | coinbase | 9,118,395 | 66.71% | 0.11% | 0.01 | 1.66 | 2.71 | 6.13 | 27.88 |
| local | SOL | index | 17,122,147 | 0 | 0 | 0.01 | 3.58 | 8.75 | 17.49 | 36.13 |
| local | SOL | kraken | 9,519,356 | 69.68% | 0.20% | 0.01 | 0.86 | 1.76 | 2.74 | 16.78 |
| ovh | BTC | coinbase | 11,072,548 | 60.28% | 0.33% | 0.01 | 0.65 | 1.92 | 5.36 | 33.78 |
| ovh | BTC | index | 24,669,966 | 0 | 0 | 0.07 | 3.08 | 7.57 | 15.56 | 48.51 |
| ovh | BTC | kraken | 15,342,966 | 61.57% | 0.38% | 0.01 | 1.04 | 2.05 | 3.93 | 23.93 |
| ovh | ETH | coinbase | 15,709,930 | 56.35% | 0.45% | 0.01 | 0.85 | 2.15 | 5.48 | 49.65 |
| ovh | ETH | index | 45,779,822 | 0 | 0 | 0.2 | 2.96 | 7.35 | 17.5 | 60.51 |
| ovh | ETH | kraken | 31,725,913 | 59.68% | 0.28% | 0.01 | 0.69 | 1.63 | 3.86 | inf |
| ovh | SOL | coinbase | 9,118,393 | 66.47% | 0.25% | 0.01 | 1.67 | 2.71 | 6.1 | 32.92 |
| ovh | SOL | index | 17,095,056 | 0 | 0 | 0.01 | 3.59 | 8.74 | 17.47 | 35.74 |
| ovh | SOL | kraken | 9,519,350 | 69.56% | 0.36% | 0.01 | 0.86 | 1.76 | 2.8 | 16.78 |

Each rule's honest distance outside the published trade range, in bps, and the windows with no trade:

| Market | Source | Rule | Quotes | Empty | 99.99th outside | Largest outside | Median room | 99th room |
|---|---|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 11,072,548 | 1.4e-04 | 0.18 | 8.31 | 7.3 | 40.9 |
| BTC | coinbase | trades±10s | 11,072,548 | 2.0e-04 | 0.2 | 5.17 | 3.68 | 22.17 |
| BTC | coinbase | trades±1s | 11,072,548 | 0.14% | 0.55 | 6.56 | 0.74 | 7.03 |
| BTC | coinbase | trades±2s | 11,072,548 | 3.2e-04 | 0.31 | 3.5 | 1.27 | 9.93 |
| BTC | coinbase | trades±30s | 11,072,548 | 1.3e-04 | 0.14 | 5.8 | 6.99 | 39.16 |
| BTC | coinbase | trades±5s | 11,072,548 | 2.2e-04 | 0.22 | 3.53 | 2.38 | 15.68 |
| BTC | kraken | Kraken's published candle 1m | 15,342,966 | 0 | 2.89 | 6.3 | 8.23 | 57.35 |
| BTC | kraken | candle 1m | 15,342,966 | 4.2e-04 | 2.94 | 6.3 | 8.24 | 57.37 |
| BTC | kraken | trades±10s | 15,342,966 | 5.0e-04 | 2.88 | 5.02 | 4.16 | 31.47 |
| BTC | kraken | trades±1s | 15,342,966 | 14.79% | 5.89 | 9.01 | 1.25 | 10.81 |
| BTC | kraken | trades±2s | 15,342,966 | 4.88% | 5.66 | 10.77 | 1.69 | 14.52 |
| BTC | kraken | trades±30s | 15,342,966 | 4.1e-04 | 1.72 | 4.07 | 7.88 | 55.77 |
| BTC | kraken | trades±5s | 15,342,966 | 0.35% | 4.21 | 8.7 | 2.78 | 22.68 |
| ETH | coinbase | candle 1m | 15,709,930 | 9.0e-05 | 1.92 | 8.16 | 7.75 | 44.92 |
| ETH | coinbase | trades±10s | 15,709,930 | 1.0e-04 | 1.91 | 8.42 | 3.92 | 23.58 |
| ETH | coinbase | trades±1s | 15,709,930 | 12.33% | 3.76 | 13.45 | 0.9 | 7.41 |
| ETH | coinbase | trades±2s | 15,709,930 | 2.84% | 3.4 | 11.17 | 1.41 | 10.36 |
| ETH | coinbase | trades±30s | 15,709,930 | 8.6e-05 | 1.26 | 8.42 | 7.44 | 42.79 |
| ETH | coinbase | trades±5s | 15,709,930 | 0.10% | 2.78 | 10.66 | 2.57 | 16.49 |
| ETH | kraken | Kraken's published candle 1m | 31,725,913 | 0 | 25.6 | 25.6 | 8.23 | 57.9 |
| ETH | kraken | candle 1m | 31,725,913 | 3.9e-04 | 9.02 | 16.1 | 8.23 | 57.9 |
| ETH | kraken | trades±10s | 31,725,913 | 1.35% | 9.17 | 15.42 | 3.77 | 30.54 |
| ETH | kraken | trades±1s | 31,725,913 | 51.85% | 9.83 | 15.87 | 1.13 | 12.33 |
| ETH | kraken | trades±2s | 31,725,913 | 30.70% | 9.96 | 15.22 | 1.41 | 14.94 |
| ETH | kraken | trades±30s | 31,725,913 | 3.8e-04 | 7.18 | 12.3 | 7.86 | 54.94 |
| ETH | kraken | trades±5s | 31,725,913 | 8.04% | 10.0 | 14.39 | 2.34 | 21.67 |
| SOL | coinbase | candle 1m | 9,118,393 | 1.4e-04 | 2.74 | 14.94 | 7.96 | 42.53 |
| SOL | coinbase | trades±10s | 9,118,393 | 2.7e-04 | 2.77 | 16.6 | 4.37 | 23.02 |
| SOL | coinbase | trades±1s | 9,118,393 | 18.01% | 5.46 | 19.73 | 0.92 | 7.44 |
| SOL | coinbase | trades±2s | 9,118,393 | 4.87% | 5.22 | 16.6 | 1.8 | 9.98 |
| SOL | coinbase | trades±30s | 9,118,393 | 1.4e-04 | 2.57 | 14.94 | 7.8 | 40.26 |
| SOL | coinbase | trades±5s | 9,118,393 | 0.25% | 4.44 | 16.6 | 2.7 | 16.06 |
| SOL | kraken | Kraken's published candle 1m | 9,519,350 | 0 | 28.06 | 31.67 | 7.52 | 60.16 |
| SOL | kraken | candle 1m | 9,519,350 | 7.8e-04 | 9.93 | 24.91 | 7.52 | 60.19 |
| SOL | kraken | trades±10s | 9,519,350 | 1.36% | 9.64 | 15.12 | 3.5 | 32.37 |
| SOL | kraken | trades±1s | 9,519,350 | 55.09% | 12.59 | 29.15 | 0.91 | 13.95 |
| SOL | kraken | trades±2s | 9,519,350 | 33.58% | 11.38 | 17.18 | 0.92 | 16.96 |
| SOL | kraken | trades±30s | 9,519,350 | 8.0e-04 | 7.15 | 12.45 | 7.09 | 58.97 |
| SOL | kraken | trades±5s | 9,519,350 | 8.79% | 10.95 | 18.23 | 2.57 | 23.96 |

The same in the calm hours:

| Market | Source | Rule | Quotes | Empty | Largest outside | Median room |
|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 1,123,105 | 4.3e-04 | 0.22 | 4.48 |
| BTC | coinbase | trades±10s | 1,123,105 | 4.2e-04 | 0.29 | 2.21 |
| BTC | coinbase | trades±1s | 1,123,105 | 0.57% | 1.37 | 0.26 |
| BTC | coinbase | trades±2s | 1,123,105 | 9.6e-04 | 0.38 | 0.65 |
| BTC | coinbase | trades±30s | 1,123,105 | 3.6e-04 | 0.22 | 4.32 |
| BTC | coinbase | trades±5s | 1,123,105 | 4.4e-04 | 0.38 | 1.38 |
| BTC | kraken | Kraken's published candle 1m | 1,261,557 | 0 | 6.3 | 4.37 |
| BTC | kraken | candle 1m | 1,261,557 | 0 | 6.3 | 4.37 |
| BTC | kraken | trades±10s | 1,261,557 | 4.5e-04 | 3.86 | 2.22 |
| BTC | kraken | trades±1s | 1,261,557 | 24.66% | 5.39 | 0.54 |
| BTC | kraken | trades±2s | 1,261,557 | 10.09% | 6.04 | 0.74 |
| BTC | kraken | trades±30s | 1,261,557 | 0 | 2.54 | 4.22 |
| BTC | kraken | trades±5s | 1,261,557 | 0.97% | 4.25 | 1.4 |
| ETH | coinbase | candle 1m | 3,468,668 | 1.6e-04 | 8.16 | 5.84 |
| ETH | coinbase | trades±10s | 3,468,668 | 2.1e-04 | 8.42 | 2.94 |
| ETH | coinbase | trades±1s | 3,468,668 | 16.42% | 11.17 | 0.66 |
| ETH | coinbase | trades±2s | 3,468,668 | 4.56% | 11.17 | 1.03 |
| ETH | coinbase | trades±30s | 3,468,668 | 1.4e-04 | 8.42 | 5.6 |
| ETH | coinbase | trades±5s | 3,468,668 | 0.24% | 10.66 | 1.91 |
| ETH | kraken | Kraken's published candle 1m | 4,970,879 | 0 | 12.0 | 5.34 |
| ETH | kraken | candle 1m | 4,970,879 | 1.0e-04 | 12.0 | 5.34 |
| ETH | kraken | trades±10s | 4,970,879 | 2.84% | 11.39 | 2.4 |
| ETH | kraken | trades±1s | 4,970,879 | 59.87% | 8.4 | 0.68 |
| ETH | kraken | trades±2s | 4,970,879 | 39.33% | 12.35 | 0.86 |
| ETH | kraken | trades±30s | 4,970,879 | 1.8e-04 | 10.77 | 5.15 |
| ETH | kraken | trades±5s | 4,970,879 | 12.99% | 11.3 | 1.46 |
| SOL | coinbase | candle 1m | 2,930,117 | 1.6e-04 | 14.94 | 6.33 |
| SOL | coinbase | trades±10s | 2,930,117 | 4.9e-04 | 16.6 | 3.61 |
| SOL | coinbase | trades±1s | 2,930,117 | 22.05% | 16.6 | 0.91 |
| SOL | coinbase | trades±2s | 2,930,117 | 6.68% | 16.6 | 1.67 |
| SOL | coinbase | trades±30s | 2,930,117 | 1.5e-04 | 14.94 | 6.3 |
| SOL | coinbase | trades±5s | 2,930,117 | 0.44% | 16.6 | 2.6 |
| SOL | kraken | Kraken's published candle 1m | 2,768,110 | 0 | 11.85 | 5.85 |
| SOL | kraken | candle 1m | 2,768,110 | 0 | 11.85 | 5.85 |
| SOL | kraken | trades±10s | 2,768,110 | 2.49% | 11.12 | 2.61 |
| SOL | kraken | trades±1s | 2,768,110 | 62.18% | 19.55 | 0.89 |
| SOL | kraken | trades±2s | 2,768,110 | 41.16% | 13.35 | 0.9 |
| SOL | kraken | trades±30s | 2,768,110 | 2.0e-04 | 11.68 | 5.82 |
| SOL | kraken | trades±5s | 2,768,110 | 13.15% | 14.24 | 1.66 |

The same in the top 1% hours:

| Market | Source | Rule | Quotes | Empty | Largest outside | Median room |
|---|---|---|---|---|---|---|
| BTC | coinbase | candle 1m | 520,648 | 0 | 1.05 | 13.58 |
| BTC | coinbase | trades±10s | 520,648 | 0 | 0.43 | 7.09 |
| BTC | coinbase | trades±1s | 520,648 | 4.6e-05 | 1.63 | 1.69 |
| BTC | coinbase | trades±2s | 520,648 | 0 | 1.63 | 2.68 |
| BTC | coinbase | trades±30s | 520,648 | 0 | 0.2 | 13.34 |
| BTC | coinbase | trades±5s | 520,648 | 0 | 0.43 | 4.69 |
| BTC | kraken | Kraken's published candle 1m | 1,054,603 | 0 | 3.99 | 17.25 |
| BTC | kraken | candle 1m | 1,054,603 | 0 | 3.99 | 17.25 |
| BTC | kraken | trades±10s | 1,054,603 | 4.7e-05 | 3.99 | 8.8 |
| BTC | kraken | trades±1s | 1,054,603 | 4.07% | 7.41 | 2.51 |
| BTC | kraken | trades±2s | 1,054,603 | 0.84% | 7.05 | 3.58 |
| BTC | kraken | trades±30s | 1,054,603 | 0 | 3.09 | 16.56 |
| BTC | kraken | trades±5s | 1,054,603 | 5.5e-04 | 5.31 | 6.04 |
| ETH | coinbase | candle 1m | 286,827 | 0 | 2.43 | 12.48 |
| ETH | coinbase | trades±10s | 286,827 | 0 | 2.43 | 6.28 |
| ETH | coinbase | trades±1s | 286,827 | 6.18% | 13.45 | 1.53 |
| ETH | coinbase | trades±2s | 286,827 | 1.02% | 4.92 | 2.4 |
| ETH | coinbase | trades±30s | 286,827 | 0 | 1.87 | 11.94 |
| ETH | coinbase | trades±5s | 286,827 | 0 | 3.41 | 4.27 |
| ETH | kraken | Kraken's published candle 1m | 892,537 | 0 | 9.05 | 16.03 |
| ETH | kraken | candle 1m | 892,537 | 0 | 9.05 | 16.03 |
| ETH | kraken | trades±10s | 892,537 | 0.12% | 7.9 | 7.63 |
| ETH | kraken | trades±1s | 892,537 | 35.61% | 12.88 | 2.28 |
| ETH | kraken | trades±2s | 892,537 | 16.54% | 15.22 | 2.89 |
| ETH | kraken | trades±30s | 892,537 | 0 | 7.9 | 15.57 |
| ETH | kraken | trades±5s | 892,537 | 2.52% | 14.39 | 4.79 |

The longest each venue went without a published trade, over every fetched hour and over the hours no halt overlaps (a gap of five minutes or more):

| Market | Venue | Hours | Longest gap | Outside halts |
|---|---|---|---|---|
| BTC-USD | coinbase | 217 | 7737.4 s | 58.3 s |
| BTC-USD | kraken | 217 | 1398.0 s | 35.4 s |
| ETH-USD | coinbase | 217 | 7737.4 s | 28.0 s |
| ETH-USD | kraken | 217 | 1400.7 s | 110.6 s |
| SOL-USD | coinbase | 217 | 9147.8 s | 69.7 s |
| SOL-USD | kraken | 217 | 1406.6 s | 101.9 s |

Each trade rule's largest honest distance outside the range, in bps, over the hours in which no halt of the source's venue falls:

| Rule | BTC coinbase | BTC kraken | ETH coinbase | ETH kraken | SOL coinbase | SOL kraken |
|---|---|---|---|---|---|---|
| trades±10s | 5.17 | 5.02 | 4.55 | 15.42 | 5.04 | 13.18 |
| trades±1s | 6.56 | 9.01 | 13.45 | 15.87 | 19.73 | 29.15 |
| trades±2s | 3.5 | 10.77 | 6.92 | 15.22 | 10.0 | 17.18 |
| trades±30s | 5.8 | 4.07 | 2.38 | 12.3 | 4.15 | 11.68 |
| trades±5s | 3.53 | 8.7 | 5.44 | 14.39 | 6.36 | 18.23 |

The hourly fill test's honest statistic, the mean size of the index's distance over an hour's fills in bps, by volatility stratum (0 the calm half of the year's hours, 4 the top 1%), and the bound each stratum's hours set; a stratum with too few hours sets none:

| Flow | Market | Stratum | Hours | Hourly mean | Spread of hourly means | Independent fills an hour | Bound | Failures if the spread is 25% wider |
|---|---|---|---|---|---|---|---|---|
| 10x | BTC | all | 216 | 0.93 | 0.35 | 328 | 2.36 | 18.8 |
| 10x | BTC | 0 | 31 | 0.58 | 0.12 | 328 | 1.07 | 17.4 |
| 10x | BTC | 1 | 79 | 0.73 | 0.15 | 328 | 1.35 | 17.0 |
| 10x | BTC | 2 | 66 | 1.00 | 0.20 | 328 | 1.83 | 16.9 |
| 10x | BTC | 3 | 33 | 1.41 | 0.21 | 328 | 2.33 | 13.9 |
| 10x | BTC | 4 | 7 | 1.82 | 0.28 | - | not set | - |
| 10x | ETH | all | 216 | 1.07 | 0.35 | 296 | 2.52 | 17.6 |
| 10x | ETH | 0 | 56 | 0.80 | 0.14 | 296 | 1.39 | 16.1 |
| 10x | ETH | 1 | 89 | 0.95 | 0.14 | 296 | 1.58 | 14.2 |
| 10x | ETH | 2 | 51 | 1.27 | 0.22 | 296 | 2.23 | 14.6 |
| 10x | ETH | 3 | 17 | 1.78 | 0.25 | 296 | 2.96 | 11.1 |
| 10x | ETH | 4 | 3 | 2.21 | 0.39 | - | not set | - |
| 10x | SOL | all | 216 | 1.15 | 0.34 | 132 | 2.60 | 15.7 |
| 10x | SOL | 0 | 82 | 0.96 | 0.15 | 132 | 1.64 | 12.6 |
| 10x | SOL | 1 | 84 | 1.08 | 0.19 | 132 | 1.93 | 12.7 |
| 10x | SOL | 2 | 36 | 1.45 | 0.31 | 132 | 2.82 | 13.7 |
| 10x | SOL | 3 | 14 | 1.91 | 0.41 | 132 | 3.78 | 11.9 |
| launch | BTC | all | 216 | 0.93 | 0.35 | 182 | 2.38 | 17.7 |
| launch | BTC | 0 | 31 | 0.58 | 0.12 | 182 | 1.08 | 15.4 |
| launch | BTC | 1 | 79 | 0.73 | 0.15 | 182 | 1.37 | 14.9 |
| launch | BTC | 2 | 66 | 1.00 | 0.20 | 182 | 1.86 | 14.7 |
| launch | BTC | 3 | 33 | 1.41 | 0.21 | 182 | 2.40 | 11.0 |
| launch | BTC | 4 | 7 | 1.82 | 0.28 | - | not set | - |
| launch | ETH | all | 216 | 1.07 | 0.35 | 113 | 2.60 | 14.3 |
| launch | ETH | 0 | 56 | 0.80 | 0.14 | 113 | 1.44 | 11.9 |
| launch | ETH | 1 | 89 | 0.95 | 0.14 | 113 | 1.66 | 9.2 |
| launch | ETH | 2 | 51 | 1.27 | 0.22 | 113 | 2.34 | 9.8 |
| launch | ETH | 3 | 17 | 1.78 | 0.25 | 113 | 3.20 | 6.1 |
| launch | ETH | 4 | 3 | 2.21 | 0.39 | - | not set | - |
| launch | SOL | all | 216 | 1.15 | 0.34 | 20 | 3.05 | 6.3 |
| launch | SOL | 0 | 82 | 0.96 | 0.15 | 20 | 1.99 | 3.8 |
| launch | SOL | 1 | 84 | 1.08 | 0.19 | 20 | 2.35 | 3.8 |
| launch | SOL | 2 | 36 | 1.45 | 0.31 | 20 | 3.42 | 4.5 |
| launch | SOL | 3 | 14 | 1.91 | 0.41 | 20 | 4.83 | 3.4 |

Proposal: {"crypto": 15.0, "crypto_room_bps": 22.88, "crypto_rule": "trades\u00b130s"}

## A skew inside the tolerance

| Rule | Flow | Class | Skew on client fills | Skimming clients a day | Skew on own fills | Own fills a day, net of diluting | At stress level 2 |
|---|---|---|---|---|---|---|---|
| interim | launch | crypto | 25.00 bps | $43.90M | 25.00 bps | $125.64M | $37.92M |
| interim | launch | fx | 5.00 bps | $24k | 5.00 bps | $0.00 | $0.00 |
| interim | launch | index | 10.00 bps | $3.55M | 10.00 bps | $13.65M | $0.00 |
| interim | launch | commodity | 10.00 bps | $1.59M | 10.00 bps | $0.00 | $0.00 |
| interim | launch | equity | 10.00 bps | $183k | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | launch | crypto | 22.88 bps | $40.18M | 22.88 bps | $113.86M | $23.20M |
| proposed per-quote rule | launch | fx | 5.00 bps | $24k | 5.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | launch | index | 10.00 bps | $3.55M | 10.00 bps | $13.65M | $0.00 |
| proposed per-quote rule | launch | commodity | 10.00 bps | $1.59M | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | launch | equity | 10.00 bps | $183k | 10.00 bps | $0.00 | $0.00 |
| hourly size test | launch | crypto | joint | $4.49M | joint | $7.40M | $187k |
| hourly size test | launch | fx | 5.00 bps | $24k | 5.00 bps | $0.00 | $0.00 |
| hourly size test | launch | index | 10.00 bps | $3.55M | 10.00 bps | $13.65M | $0.00 |
| hourly size test | launch | commodity | 10.00 bps | $1.59M | 10.00 bps | $0.00 | $0.00 |
| hourly size test | launch | equity | 10.00 bps | $183k | 10.00 bps | $0.00 | $0.00 |
| interim | 10x | crypto | 25.00 bps | $439.01M | 25.00 bps | $125.64M | $37.92M |
| interim | 10x | fx | 5.00 bps | $236k | 5.00 bps | $0.00 | $0.00 |
| interim | 10x | index | 10.00 bps | $35.45M | 10.00 bps | $13.65M | $0.00 |
| interim | 10x | commodity | 10.00 bps | $15.88M | 10.00 bps | $0.00 | $0.00 |
| interim | 10x | equity | 10.00 bps | $1.83M | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | 10x | crypto | 22.88 bps | $401.79M | 22.88 bps | $113.86M | $23.20M |
| proposed per-quote rule | 10x | fx | 5.00 bps | $236k | 5.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | 10x | index | 10.00 bps | $35.45M | 10.00 bps | $13.65M | $0.00 |
| proposed per-quote rule | 10x | commodity | 10.00 bps | $15.88M | 10.00 bps | $0.00 | $0.00 |
| proposed per-quote rule | 10x | equity | 10.00 bps | $1.83M | 10.00 bps | $0.00 | $0.00 |
| hourly size test | 10x | crypto | joint | $44.90M | joint | $7.18M | $187k |
| hourly size test | 10x | fx | 5.00 bps | $236k | 5.00 bps | $0.00 | $0.00 |
| hourly size test | 10x | index | 10.00 bps | $35.45M | 10.00 bps | $13.65M | $0.00 |
| hourly size test | 10x | commodity | 10.00 bps | $15.88M | 10.00 bps | $0.00 | $0.00 |
| hourly size test | 10x | equity | 10.00 bps | $1.83M | 10.00 bps | $0.00 | $0.00 |

Under the hourly size test, by crypto market and volatility stratum at the proposed bounds, each stratum at its share of the year's hours: whether the bound binds, a fill at the first spread's skew raising the mean size past the headroom so that diluting costs something, and the hour the signer chooses, with the narrowest first spread that would bind. A stratum with no bound that applies is untested:

| Flow | Market | Stratum | Share of hours | Headroom | Rise at the first spread | Binds | Spread that binds | Round trips pay | Client skew | Own skew | Own notional an hour | Diluting skew | Diluting notional an hour | Diluting cost a day | Skimming clients a day | Own fills a day, net |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| launch | BTC-USD | 0 | 50.01% | 0.50 bps | 1.33 bps | True | 1.1 bps | False | 1.10 bps | 0.00 bps | $0.00 | 0.29 bps | $5.07M | $10k | $662k | -$10k |
| launch | BTC-USD | 1 | 29.99% | 0.64 bps | 1.14 bps | True | 1.5 bps | False | 1.40 bps | 0.00 bps | $0.00 | 0.54 bps | $0.00 | $0.00 | $505k | $0.00 |
| launch | BTC-USD | 2 | 15.00% | 0.87 bps | 0.91 bps | True | 2.0 bps | False | 2.01 bps | 0.00 bps | $0.00 | 1.46 bps | $68.10M | $13k | $361k | -$13k |
| launch | BTC-USD | 3 | 4.00% | 0.99 bps | 0.66 bps | False | 2.5 bps | True | 22.88 bps | 22.88 bps | $7.28B | 2.00 bps | $472.64B | $0.00 | $1.10M | $2.66M |
| launch | BTC-USD | 4 | 1.01% | untested | 0.55 bps | False | none | True | 22.88 bps | 22.88 bps | $7.28B | 0.00 bps | $0.00 | $0.00 | $276k | $670k |
| launch | ETH-USD | 0 | 50.01% | 0.64 bps | 2.06 bps | True | 1.5 bps | False | 1.40 bps | 0.00 bps | $0.00 | 0.34 bps | $0.00 | $0.00 | $378k | $0.00 |
| launch | ETH-USD | 1 | 29.99% | 0.71 bps | 1.83 bps | True | 1.8 bps | False | 1.71 bps | 0.00 bps | $0.00 | 0.49 bps | $0.00 | $0.00 | $275k | $0.00 |
| launch | ETH-USD | 2 | 15.00% | 1.07 bps | 1.47 bps | True | 2.6 bps | False | 2.51 bps | 0.00 bps | $0.00 | 1.25 bps | $0.00 | $0.00 | $202k | $0.00 |
| launch | ETH-USD | 3 | 4.00% | 1.42 bps | 1.03 bps | False | 3.6 bps | True | 22.88 bps | 22.88 bps | $4.10B | 3.00 bps | $207.66B | $0.00 | $492k | $1.43M |
| launch | ETH-USD | 4 | 1.01% | untested | 0.82 bps | False | none | True | 22.88 bps | 22.88 bps | $4.10B | 0.00 bps | $0.00 | $0.00 | $124k | $359k |
| launch | SOL-USD | 0 | 50.01% | 1.03 bps | 1.55 bps | True | 2.1 bps | False | 2.01 bps | 0.00 bps | $0.00 | 0.84 bps | $0.00 | $0.00 | $19k | $0.00 |
| launch | SOL-USD | 1 | 29.99% | 1.27 bps | 1.40 bps | True | 2.5 bps | False | 2.51 bps | 0.00 bps | $0.00 | 1.56 bps | $588k | $440.01 | $14k | -$440.01 |
| launch | SOL-USD | 2 | 15.00% | 1.97 bps | 1.08 bps | False | 3.7 bps | True | 22.88 bps | 22.88 bps | $1.29B | 2.60 bps | $28.05B | $0.00 | $63k | $1.73M |
| launch | SOL-USD | 3 | 4.00% | 2.91 bps | 0.76 bps | False | 5.5 bps | True | 22.88 bps | 22.88 bps | $1.29B | 2.60 bps | $10.48B | $0.00 | $17k | $460k |
| launch | SOL-USD | 4 | 1.01% | untested | 1.22 bps | False | none | True | 22.88 bps | 22.88 bps | $1.29B | 0.00 bps | $0.00 | $0.00 | $4k | $116k |
| 10x | BTC-USD | 0 | 50.01% | 0.50 bps | 1.33 bps | True | 1.1 bps | False | 1.10 bps | 0.00 bps | $0.00 | 0.29 bps | $50.68M | $104k | $6.62M | -$104k |
| 10x | BTC-USD | 1 | 29.99% | 0.64 bps | 1.14 bps | True | 1.5 bps | False | 1.40 bps | 0.00 bps | $0.00 | 0.54 bps | $0.00 | $0.00 | $5.05M | $0.00 |
| 10x | BTC-USD | 2 | 15.00% | 0.87 bps | 0.91 bps | True | 2.0 bps | False | 2.01 bps | 0.00 bps | $0.00 | 1.46 bps | $680.99M | $132k | $3.61M | -$132k |
| 10x | BTC-USD | 3 | 4.00% | 0.99 bps | 0.66 bps | False | 2.5 bps | True | 22.88 bps | 22.88 bps | $7.28B | 2.00 bps | $745.88B | $0.00 | $10.97M | $2.66M |
| 10x | BTC-USD | 4 | 1.01% | untested | 0.55 bps | False | none | True | 22.88 bps | 22.88 bps | $7.28B | 0.00 bps | $0.00 | $0.00 | $2.76M | $670k |
| 10x | ETH-USD | 0 | 50.01% | 0.64 bps | 2.06 bps | True | 1.5 bps | False | 1.40 bps | 0.00 bps | $0.00 | 0.34 bps | $0.00 | $0.00 | $3.78M | $0.00 |
| 10x | ETH-USD | 1 | 29.99% | 0.71 bps | 1.83 bps | True | 1.8 bps | False | 1.71 bps | 0.00 bps | $0.00 | 0.49 bps | $0.00 | $0.00 | $2.75M | $0.00 |
| 10x | ETH-USD | 2 | 15.00% | 1.07 bps | 1.47 bps | True | 2.6 bps | False | 2.51 bps | 0.00 bps | $0.00 | 1.25 bps | $0.00 | $0.00 | $2.02M | $0.00 |
| 10x | ETH-USD | 3 | 4.00% | 1.42 bps | 1.03 bps | False | 3.6 bps | True | 22.88 bps | 22.88 bps | $4.10B | 3.00 bps | $304.53B | $0.00 | $4.92M | $1.43M |
| 10x | ETH-USD | 4 | 1.01% | untested | 0.82 bps | False | none | True | 22.88 bps | 22.88 bps | $4.10B | 0.00 bps | $0.00 | $0.00 | $1.24M | $359k |
| 10x | SOL-USD | 0 | 50.01% | 1.03 bps | 1.55 bps | True | 2.1 bps | False | 2.01 bps | 0.00 bps | $0.00 | 0.84 bps | $0.00 | $0.00 | $186k | $0.00 |
| 10x | SOL-USD | 1 | 29.99% | 1.27 bps | 1.40 bps | True | 2.5 bps | False | 2.51 bps | 0.00 bps | $0.00 | 1.56 bps | $5.88M | $4k | $139k | -$4k |
| 10x | SOL-USD | 2 | 15.00% | 1.97 bps | 1.08 bps | False | 3.7 bps | True | 22.88 bps | 22.88 bps | $1.29B | 2.60 bps | $29.55B | $0.00 | $634k | $1.73M |
| 10x | SOL-USD | 3 | 4.00% | 2.91 bps | 0.76 bps | False | 5.5 bps | True | 22.88 bps | 22.88 bps | $1.29B | 2.60 bps | $11.04B | $0.00 | $169k | $460k |
| 10x | SOL-USD | 4 | 1.01% | untested | 1.22 bps | False | none | True | 22.88 bps | 22.88 bps | $1.29B | 0.00 bps | $0.00 | $0.00 | $43k | $116k |
