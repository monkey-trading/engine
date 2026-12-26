<!-- prose-check -->
# Binary options

Binary options on BTC-USD and ETH-USD are priced from a volatility level. Use this runbook to run
the worker that keeps that level set, and to act when `binary_vol_stale` or the worker's alerts
fire. Use it also to refresh the caps of the ladders when the index leaves the band of prices for
which they were derived.

A ladder is the set of strikes that the engine lists for one expiry of an underlying, daily or
weekly. The house is the account that takes the other side of every trade. A ladder's caps limit
what the house can lose on each strike and expiry. The index is the underlying's price, from which
the engine settles each expiry.

The engine lists, quotes and settles binary options by itself. The volatility level is the one input
that the operator supplies, and **no binary option trades unless the worker, or the operator by
hand, keeps it set**. The steps use the shell variables that [Variables](reference.md#variables)
sets up. Commands, configuration keys and output call a running trading server a node.

## What the level does

Each underlying has one level, the 30-day volatility that every strike's price is scaled from. The
level is in basis points, each a hundredth of a percent, so 4500 is a volatility of 45%. Setting it
is an administrative instruction that the operator's key signs, and the public log records it.

- A level is accepted only inside the underlying's limits: 1000 to 17500 basis points for BTC-USD
  and 1000 to 22500 for ETH-USD.
- A level may differ by at most 75 basis points from every level that applied over the last minute.
  It may differ by at most 650 basis points for BTC-USD, or 750 for ETH-USD, from every level that
  applied over the last hour.
  Both windows roll with the time at which the level is set.
- A move larger than either limit is rejected with
  `the volatility level moves faster than the underlying's steps allow`. To move a level far, set it
  again in steps inside both limits.
- A level must be set at least 5 seconds after the underlying's level was last set. An earlier
  setting is rejected with `the volatility level is set at most once in five seconds`.
- A BTC-USD level can be used to price strikes for 10 minutes after it is set, and an ETH-USD level
  for 15 minutes. That period is the level's staleness limit. The worker sets the level at least
  every third of that period, so that two missed updates do not stop trading.
- The first level set on an underlying makes the engine list its daily and weekly ladders at once.
  No new ladder is listed while the level is stale, and a lapsed level stops no settlement.
- Making an underlying's own market reduce-only, as [Make markets reduce-only](reduce-only.md)
  describes, stops new bets on all of its binary options. A holder can still sell a bet back. The
  reduce-only switch for every market, and a market restriction, have the same effect. The strikes
  then show `tradable: false` with the reason `reduce_only`, their prices, and no capacity.

While a level is older than its staleness limit, **every strike on that underlying rejects every
order**, including a sale back. The strikes show `tradable: false` with the reason `stale_level` in
`GET /v1/binaries`.

An expiry's settlement window is the period over which the engine averages the index to settle it.
While a level is stale, expiries that have reached their settlement window still settle, because
settlement uses the index and not the level. A stale level does not change positions already held.

## The worker

`engine admin sync-binary-vol --watch` is a separate operator service, like the benchmark worker in
[The benchmark worker](deploy-and-rollback.md#the-benchmark-worker). The two workers and any
hand-signed change share the operator key and its one nonce sequence.

Each worker reads the nonce just before it signs. Another process using the operator key, such as
the other worker or a hand-signed change, may use that nonce first. The worker then signs again on
the next nonce, up to three times. The owner approves the worker once, when it is deployed, and not
each level that it signs.

The worker reads the 30-day volatility index of a crypto options venue, with a plain request that
needs no API key. The worker reads the index for each underlying that meets two conditions.
`GET /v1/binaries` shows a `vol_range` for it, and `[binary_vol]` names a source currency for it.
The worker signs `set-binary-vol` with the operator key. Each pass takes these steps:

1. It reads `GET /v1/binaries`. That gives each underlying's level, when the level was set,
   `vol_range` and `min_set_interval_ms`. `vol_range` is the lowest and highest level that can be
   set now. `min_set_interval_ms` is the least time between two settings of the level, which is 5
   seconds.
2. It reads the source's newest one-minute reading, and rejects one older than `max_age`.
3. It will not sign a reading more than `sanity_margin_bps` outside the underlying's limits. Nor
   will it sign a reading more than `max_jump_bps` from the current level, when that level can still
   price strikes. In either case it signs nothing, and pages `binary_vol_source_implausible`.
4. It clamps any other reading into `vol_range`, and waits out `min_set_interval_ms` since the level
   was last set. It then signs the clamped level.

A notice of a parameter change can drop an underlying from the parameters. That underlying keeps its
`vol_range` while strikes on it are listed, since they stay quotable under the pricing terms they
were listed with. The worker therefore goes on setting its level until they expire.

An underlying with a range and no source currency in `[binary_vol]` is logged and left unset, and
its level lapses.

The worker reaches a reading beyond the steps by setting the level several times, once every 30
seconds, as the steps allow. A failed pass retries after one second, then two, doubling up to
`interval`.

A pass runs every `interval`. `GET /v1/binaries` also gives each underlying's
`shortest_staleness_ms`. That is the shortest staleness limit among the pricing terms that quote the
underlying's strikes. Those are the current terms and the terms that each listed strike was listed
with. When a third of any underlying's `shortest_staleness_ms` is shorter than `interval`, the next
pass runs after that third instead.

The worker keeps no state of its own. The trading server holds the level and the time at which it
was set. The worker reads both at each pass, so a restarted worker continues from the current level.

The configuration is `[binary_vol]`, which `config/benchmark-publishers.toml` carries for the
releases:

| Key | Meaning |
| --- | --- |
| `source` | The source's volatility index endpoint, the official HTTPS address the configuration check names. |
| `interval` | How often a pass runs, at most 3 minutes. |
| `timeout` | One source request's deadline. |
| `max_age` | How old the source's newest reading may be. Default 10 minutes. |
| `sanity_margin_bps`, `max_jump_bps` | The limits in step 3, in basis points. The defaults are 2000 and 3000. |
| `[[underlyings]]` | Each underlying's `market` id and the source's `currency` for it. |

Deploy the worker as the benchmark worker is deployed, with these parts:

- its own service, on a host of its own;
- `OPERATOR_KEY_FILE` for that process alone, and the trading server's pin;
- once the configuration names `operator.pq_public_key`, `OPERATOR_PQ_KEY_FILE` and its passphrase,
  as [Run the workers](operator-pq-key.md#run-the-workers) describes;
- an alert outbox of its own, in a directory named after the trading server's outbox directory with
  `-binary-vol-worker` added. That directory must be creatable, writable and persistent on the
  worker's host.

Start it with this command, with `[binary_vol]` in the configuration.

**Changes the live system.** The worker signs volatility levels with the operator's key and sends
them to the live trading server, so the owner must approve the worker before its first start.

```shell
$ENGINE admin --config $CONFIG --node $API --pin $PIN sync-binary-vol --watch
```

Once it runs, `GET /v1/binaries` shows each underlying's level set again within each `interval`. As
with the benchmark worker, a production configuration gives it no webhook. Its alerts therefore
appear only in its own log, so watch that log.

## When `binary_vol_stale` fires

The alert fires once for each underlying whose level is missing or has lapsed. It covers only these
underlyings:

- an underlying that the protocol parameters name, whether or not strikes on it are listed;
- an underlying that a notice has dropped, while a strike on it is still listed.

The alert resolves only when a level that can price strikes is set, or when neither the parameters
nor a listed strike name the underlying. Its `market` field names the underlying. When the trading
server starts with no level set, the alert fires until the worker first sets one.

1. Check that the trading server is processing instructions, as
   [Restart and recovery](restart-and-recovery.md) describes. A level cannot be set while the trading
   server is stopped, or while it holds instructions back.
2. Check that the worker is running, then read its log. Its alerts name the cause:

   | Alert | Cause | What to do |
   | --- | --- | --- |
   | `binary_vol_sync_failed` | The worker could not set a level. The message names one of the causes listed below the table. The worker retries. | Check the source's address and the worker's host. If the engine rejected a level, read its reason against `vol_range`. |
   | `binary_vol_source_implausible` | The source gives a reading that the worker will not sign. The worker signs nothing for that underlying until the source gives a plausible reading. | Compare the reading with the venue's own page. If the source is wrong, set the level by hand below. |

   `binary_vol_sync_failed` names one of these causes:

   - the source failed, or gave a reading that the worker cannot use or will not sign;
   - the trading server did not answer, or returned an error;
   - another use of the operator key, such as the benchmark worker or a hand-signed change, took the
     nonce on each attempt;
   - the parameters leave no level that can be set now;
   - the operator's key could not sign;
   - the engine rejected the level.

3. While the source fails, set the level by hand, within the range that `GET /v1/binaries` shows. If
   the worker is running, stop it first, because it signs a level of its own on every pass. Setting
   the level by hand keeps the strikes trading until the source returns.

   **Changes the live system.** The owner must approve each hand-set instruction, because it moves
   the price of every strike on the underlying. Have the exact command ready when you ask.

   ```shell
   curl -sf $API/v1/binaries | jq -c '.underlyings[] | {market, symbol, volatility, vol_range}'
   $ENGINE admin --config $CONFIG --node $API --pin $PIN set-binary-vol <market> --level-bps <bps>
   ```

   `<market>` is the underlying's market id from the first command's output. `<bps>` is the level
   that applied before it lapsed, or the nearest level inside `vol_range`. The instruction has been
   applied when the last line is `[{"type":"admin_applied"}]`. If the engine rejected it, the
   command ends with `Error: the engine rejected the command: <reason>`, and the level is unchanged.

   `shortest_staleness_ms` is a field of each underlying's `volatility` in the first command's
   output. It is the shortest staleness limit among the pricing terms that quote the underlying's
   strikes. Until the worker works again, set the level again on this schedule:
   - at least every third of `shortest_staleness_ms`;
   - no sooner than `min_set_interval_ms` after the level was last set.

4. Confirm that the strikes of the underlying `<market>` trade again:

   ```shell
   curl -sf $API/v1/binaries | jq -c '.underlyings[] | select(.market == <market>) | [.expiries[].strikes[] | .tradable] | unique'
   ```

   The output is `[true]`.

## When the index leaves the ladders' band

The caps' ceilings and the settlement window hold for a band of index prices around the price at
which the options calibration study derived them. The band is in
`research/options-calibration/results/binary_rules.json` (`spot_band_low_usd` and
`spot_band_high_usd`).

When BTC-USD or ETH-USD leaves its band, derive the ladders and caps again at the current price. Use
the study's `ladder` stage, given each underlying's price with `--spot`, then its `binrules` and
`binproposal` stages, as [the study's README](../../research/options-calibration/README.md) gives
them.

The result is a proposal. The new values reach the engine only through a notice of seven days or a
vote, as the other trading settings do. They apply only to ladders listed after they take effect.
The week's daily ladders keep the strike step that they were listed with until the next weekly
ladder is listed.

## How to tell it is resolved

`GET /v1/binaries` shows `prices: true` for each underlying, and `binary_vol_stale` has resolved.

**When to escalate.** Tell the owner in either of two cases:

- a level is rejected each time;
- the owner cannot be reached before an expiry's cut-off.

An expiry's cut-off is the time before the expiry from which nothing trades. A lapsed level never
changes a settlement.
