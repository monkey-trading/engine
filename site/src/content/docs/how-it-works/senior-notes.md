---
title: Senior notes
description: How senior notes lend USDC to the house for a coupon, and how subscription, redemption and ranking work.
---

Senior notes let outside investors lend USDC to the house for a yearly coupon. The house is the
account that takes the other side of every trade. This page covers how you subscribe, what the
coupon is, how notes rank and how you redeem.

## Subscribing and the coupon

You subscribe by moving cash that you could withdraw into notes, at least **10** USD at a time. Your
holding is a claim in USD. It is not margin.

The coupon is a yearly rate. Your volume tier raises it by a boost, which is a share of the coupon
itself. The coupon is added to your claim at the end of each one-day staking period. It is owed
before distributions to stakers.

## Ranking and the limit k

The notes rank above the house's own equity. The house's own equity is its net asset value (NAV)
less the value of the notes. For the notes, NAV leaves out house deposits that Ethereum has not yet
finalised. Your notes lose value only once that equity is gone.

A new subscription must leave the notes' claims within **k** times the house's own equity. A vote
sets k. The house's own equity counts in full only once it reaches the $30.5 million staking
reserve. Below that, it counts only as far as capital donated to the house covers it. Existing
claims can later exceed that limit, for example as coupon is added.

## Redeeming

You queue part or all of your claim, one request at a time. A part is at least **10** USD. A request
falls due after the redemption notice.

The trading server pays due requests in queue order, at the notes' value on the day of payment,
while the house's cash covers them. A partial redemption pays only the amount that you named, at the
notes' value on the day of payment. The coupon that accrues while the request waits stays in the
rest of your claim.

## Launch terms

The launch settings set these terms. A vote can change them afterwards.

| Term | Value |
| --- | --- |
| Coupon | 6% a year |
| Coupon boost at tiers 0, 1, 2 and 3 | 0, 1, 28 and 289 basis points (bps) of the coupon |
| k | 0, so the notes are closed |
| Redemption notice | 28 days |
| Cut notice | 56 days |

A basis point is a hundredth of a percent. The cut notice is the wait before a change that is worse
for holders takes effect. A vote must raise k above zero before anyone can subscribe.

See
[Senior notes](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#senior-notes)
for every rule. [Launch values](/how-it-works/launch-values/) lists the volume tiers.
