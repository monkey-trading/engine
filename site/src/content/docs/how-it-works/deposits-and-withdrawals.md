---
title: Deposits and withdrawals
description: How USDC reaches your account, how a withdrawal is approved and paid, and how you recover your funds if checkpoints stop.
---

This page explains how you fund your account and take money out. Your collateral is USDC, held in
the vault, a smart contract on Arbitrum One. The trading server records its state in checkpoints,
which are signed fingerprints of the whole state that the enclave posts to the vault. The enclave is
the protected part of the trading server.

## Depositing

You deposit USDC to the vault. A deposit must be between **10** and **1,000,000,000** USDC.

Before your deposit is credited, your wallet must sign an eligibility declaration. The trading
server also screens your account and the address that paid the deposit. A deposit that screening has
not yet cleared stays pending and is credited once it clears. A deposit that screening confirms as
sanctioned is held and never credited.

The trading server reads the blockchain through several RPC providers, which are services that
supply blockchain data. A majority of them must report that Arbitrum has confirmed your deposit
before you can use it as margin. You can withdraw it once Ethereum has finalised its block.

## Withdrawing

You request a withdrawal with your own wallet key. A session key cannot withdraw. The amount must be
at least **10** USDC.

A withdrawal has three steps:

1. Your request joins a public first-in, first-out queue.
2. The queue approves requests in order, as far as the USDC in the vault allows.
3. The enclave signs an authorisation for each approval. It does so after the vault has accepted a
   checkpoint that covers the approval and Ethereum has finalised that checkpoint.

An authorisation is valid for **24 hours**. Anyone can submit it to the vault, which then pays you.
If it expires, you ask for a new one.

## When the vault pays

The vault does not pay at once. In general, three kinds of wait apply:

- A checkpoint has a challenge window, which is **60 minutes** at launch. During it, a false
  checkpoint can be stopped.
- Payments against checkpoints less than a day old share a cap. The cap is a tenth of the total of
  two amounts. The first is the USDC that the vault holds. The second is the payments counted in the
  last 24 to 25 hours.
- A challenge to a checkpoint holds payments until it resolves.

Two parties can also pause withdrawals. The guardian is a multisig wallet whose pause lasts seven
days. The timelock is the governance contract that applies changes to the vault after a delay. A
timelock pause lasts until the timelock lifts it. The trading rules give the exact conditions.

## If checkpoints stop

If the enclave posts no checkpoint for **14 days**, anyone can start the vault's exit. You then have
**30 days** to register your claim. The vault pays claims in proportion from the USDC it holds.

For every rule and exception, read
[Deposits, withdrawals and the exit](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#deposits-withdrawals-and-the-exit).
