---
title: MONKEY and staking
description: How traders earn MONKEY from realised losses, and how staked MONKEY earns a daily USDC distribution.
---

MONKEY is a token that the protocol shares among traders and that stakers hold to earn USDC. This
page covers how traders earn it, how stakers earn USDC, and what happens when you unstake.

## Earning MONKEY

A reward period lasts **ten minutes**. At the end of each period, the period's MONKEY budget is shared
among the accounts that lost money on their trades in that period. Unused budget is cancelled. Each account's share is
proportional to its weight, which is based on its realised trading losses. Winning trades do not
offset losses.

The amount is **100,000** MONKEY a period at launch, and it halves every **182.5 days**. Your volume
tier raises your weight, as [Launch values](/how-it-works/launch-values/) lists.

In general, these rules reduce your weight:

- A debt that the house writes off for you first reduces your weight in the current period. The part
  that your losses cannot absorb is charged against your later weight. The house is the account that
  takes the other side of every trade.
- Your weight is zero while your cash is negative at the end of the period.
- Negative cash in any of your sub-accounts also sets your weight to zero.

You claim MONKEY from the minter contract, with a proof against one of the vault's checkpoints. The
trading rules list the losses that count.

## Staking

You stake MONKEY in the staking contract on Arbitrum. The trading server reads your stake from the
staking contract. A staking period lasts one day. Once the period has ended and the trading server
has read the staking contract up to that time, it distributes USDC to stakers in proportion to their
stakes.

The distribution is the lesser of the house's net asset value and its cash, less a reserve of
**$30.5 million**. Both figures are reduced for senior notes, client debts and deposits that are not
yet final. The house's payable cash also limits it. You claim it from the vault.

## Bug bounty awards and operators

Bug bounty awards pay people who report vulnerabilities, and a vote approves each one. Each
distribution pays the approved awards first. Awards take at most 5% of a distribution and at most
50,000 USDC at launch, so a large award is paid over several distributions.

An operator is a party that runs the trading server. While elected operators take turns, a fifth of
what the awards leave goes to the operators in proportion to their time in office. The stakers
receive the rest.

## Unstaking

Unstaking takes **28 days**. Starting another unstake restarts the 28 days. A staker who commits a
vote in a price dispute can be slashed for voting against the outcome or not revealing the vote. A
proven fault can take up to the operator's locked self-bond, which is the MONKEY that the operator
stakes as a candidate. A slash takes part of the stake as a penalty, and a dispute can hold an
unstake.

See
[MONKEY and staking](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#monkey-and-staking)
for every rule.
