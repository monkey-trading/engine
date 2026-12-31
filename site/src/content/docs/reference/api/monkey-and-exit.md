---
title: MONKEY, distributions and the exit
description: How a client reads claim proofs for MONKEY and USDC distributions, the exit proofs, MONKEY totals, closed staking periods and bug bounty awards.
---

MONKEY is the protocol's token. A staking period is the interval for which USDC distributions are paid, which answers call an `epoch`. A claim proof shows an account's cumulative amount against a signed checkpoint.

| Method | Path | What it does |
| --- | --- | --- |
| GET | `/v1/accounts/{address}/emissions` | Returns the proof of an account's cumulative MONKEY entitlement. |
| GET | `/v1/accounts/{address}/distributions` | Returns the proof of an account's cumulative USDC distributions. |
| GET | `/v1/accounts/{address}/exit` | Returns the proofs an account needs for the vault's exit. |
| GET | `/v1/monkey` | Returns MONKEY emission, staking and distribution totals. |
| GET | `/v1/monkey/activity` | Returns the newest loss allocations, stakes, unstakes and slashes. |
| GET | `/v1/monkey/distributions` | Returns closed staking periods. |
| GET | `/v1/awards` | Returns bug bounty awards, the queue and the cap. |

## Claim proofs

The emissions proof is the input of the minter's `claimEmissions`, and the distributions proof is the input of the vault's `claimDistribution`. The two answers have the same form.

An answer gives `seq` and `root`, the checkpoint that the proof is against, with `entitled`, the cumulative amount in base units, and `siblings`. `claimable` says whether the vault has recorded that checkpoint. `payable_from` is a Unix time in seconds. A `later` proof can sit at a newer checkpoint. See [claim proofs](https://github.com/monkey-trading/engine/blob/main/docs/api.md#claim-proofs) for the signing-key condition. A 404 means no checkpoint holds an amount for the account yet.

## The exit

If the enclave stops posting checkpoints for long enough, anyone can start the vault's exit. `GET /v1/accounts/{address}/exit` returns the proofs for the exit's checkpoint: `terms`, `account`, `approvals`, `queued`, `distribution`, `pending_deposits` and `unfinalised_credits`. The account registers its claim with the vault during the claim window, and the vault pays registered claims from its client pool and its distribution pool. See [the API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#the-exit) for the pools.

`engine exit-proof` builds the same proofs from the published log.

## Totals and activity

`GET /v1/monkey` returns `emissions`, `staking` and `distribution`, each `null` until the operator initialises it. `GET /v1/monkey/activity` and `GET /v1/monkey/distributions` return entries newest first. Both take `limit`, from 1 to **200** with a default of 50, and `before`.

## Bug bounty awards

A passed vote of the rotation set approves each award. `GET /v1/awards` returns the `cap`, the `queue` of unpaid awards, the `paid` awards and `paid_total`. Each award gives its `recipient`, `severity`, `advisory`, `amount`, `paid` and `owed`.

For the proof fields, the exit and the award rules, see the [API reference](https://github.com/monkey-trading/engine/blob/main/docs/api.md#monkey-distributions-and-the-exit).
