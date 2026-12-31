---
title: Quick start
description: The steps from a new wallet to a first trade, a closed position and a withdrawal.
---

This page follows a new trader from wallet to first trade. The
[API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md) gives each request's
fields, errors and edge cases.

Most requests that act for your account carry your signature, a nonce and an expiry. The nonce is a
counter that makes each request take effect once.
[Request signing](https://github.com/monkey-trading/engine/blob/main/docs/api.md#signing-requests)
explains the format.

## 1. Declare your eligibility

Before your first deposit is credited, your wallet signs an eligibility declaration. Send it with
`POST /v1/eligibility`. You declare that you are a professional or eligible client. The trading
server screens your account and the network address of your requests.

## 2. Register a session key

A session key is a short-lived key, typically held in your browser. It places and cancels orders
without a wallet prompt, and cannot move funds. Register one with `POST /v1/session-keys`.
[Session keys](/how-it-works/session-keys/) describes them.

## 3. Deposit USDC

Deposit USDC into the vault, the contract on Arbitrum One that holds your collateral. Your wallet
first approves the vault to spend the USDC, then calls the vault's `deposit` function. The amount is
in units of 0.000001 USDC. The trading server credits it once it has observed and screened it.
[Deposits and withdrawals](/how-it-works/deposits-and-withdrawals/) has the detail.

## 4. Preview an order

A preview shows what an order would do now. Market 1 is BTC-USD.

```http
GET /v1/accounts/<address>/preview?market=1&side=buy&qty=0.5
```

Replace `<address>` with your account's address. The answer gives the execution price, your margin
after the order, and any reason for rejection.

## 5. Place an order

Place an order with `POST /v1/orders`. The order's `kind` field holds an object, such as
`"kind": {"kind": "market", "quoted": "<price>"}`, where `quoted` is the price you were shown. A
limit or stop order puts its `price` inside that object. The maximum slippage check applies to
market orders only. The trading server rejects a market order if its price is worse than `quoted` by
more than your maximum slippage.

A market order placed in a pre-open window waits for the reopening and fills there with no slippage
check. You can attach a `take_profit` and `stop_loss`.
[Trades and pricing](/how-it-works/trades-and-pricing/) describes each order type.

## 6. Close the position

Close a position with an opposite order marked `reduce_only`, or close whole positions with
`POST /v1/positions/close-all`. You pay the spread again when you close, and a winning trade pays a
profit fee. [Spreads and fees](/how-it-works/spreads-and-fees/) explains both.

## 7. Withdraw

Request a withdrawal with `POST /v1/withdrawals`, signed by your wallet itself, not by a session
key. The request first waits in a public first-in, first-out queue.

The vault must accept a checkpoint that covers the approval, and Ethereum must finalise that
checkpoint's block. A checkpoint is a signed fingerprint of the trading server's state. Then fetch
your signed authorisation from `GET /v1/accounts/<address>/payouts` and submit it to the vault's
`withdraw` function within 24 hours.

[Deposits and withdrawals](/how-it-works/deposits-and-withdrawals/) covers the waiting period and
the limits, including the challenge window, a waiting period in which a false checkpoint can be
challenged.
