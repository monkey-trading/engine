# Binary options

Use this runbook to run the worker that keeps the volatility level set, from which binary options on
BTC-USD and ETH-USD are priced. Use it also to act when `binary_vol_stale` or the worker's alerts
fire, and to refresh the ladders' caps when the index leaves the band they were derived for.

The engine lists, quotes and settles binary options by itself. The volatility level is the one input
that the operator supplies, and **no binary option trades unless the worker, or the operator by
hand, keeps it set**. The steps use the shell variables that [Variables](reference.md#variables)
sets up.

## What the level does

Each underlying has one level, the 30-day volatility that every strike's price is scaled from. The
level is in basis points of one, so 4500 is 45 volatility points. Setting it is an administrative
instruction that the operator's key signs, and the public log records it.

- A level is accepted only inside the underlying's limits: 1000 to 17500 for BTC-USD and 1000 to
  22500 for ETH-USD.
- A level may differ by at most 75 from every level that applied over the last minute. It may differ
  by at most 650 for BTC-USD, or 750 for ETH-USD, from every level that applied over the last hour.
  Both windows roll with the time of the set.
- A larger move is rejected with
  `the volatility level moves faster than the underlying's steps allow`. To move a level far, set it
  again in steps inside both limits.
- A set must come at least 5 seconds after the last set on the underlying.
- A BTC-USD level can be used to price strikes for 10 minutes after it is set, and an ETH-USD level
  for 15 minutes. The worker sets the level at least every third of that, so that two missed sets do
  not stop trading.
- The first level set on an underlying makes the engine list its daily and weekly ladders at once.
  No new ladder is listed while the level is stale, and a lapsed level stops no settlement.
- Reduce-only on an underlying's own market, as [Make markets reduce-only](reduce-only.md)
  describes, stops new bets on all of its binary options. A holder can still sell a bet back. The
  market-wide switch and a restriction do the same.
- The strikes then show `tradable: false` with the reason `reduce_only`, their prices, and no
  capacity.

While a level is older than its staleness, **every strike on that underlying rejects every order**,
including a sale back. The strikes show `tradable: false` with the reason `stale_level` in
`GET /v1/binaries`.

Expiries that have reached their settlement window still settle, since settlement reads the index
and not the level, and no new ladder is listed. Positions already held are not touched.

## The worker

`engine admin sync-binary-vol --watch` is a separate operator service, like the benchmark worker in
[The benchmark worker](deploy-and-rollback.md#the-benchmark-worker). The two workers and any
hand-signed change share the operator key and its one nonce sequence.

Each worker reads the nonce just before it signs. When another signing key took that nonce first,
the worker signs again on the next nonce, up to three times. The owner approves the worker once,
when it is deployed, and not each set that it signs.

The worker reads the 30-day volatility index of a crypto options venue, with a plain request and no
key. It reads it for each underlying that `GET /v1/binaries` shows a `vol_range` for, and that
`[binary_vol]` names a source currency for. It signs `set-binary-vol` with the operator key. Each
pass takes these steps:

1. It reads `GET /v1/binaries`. That gives each underlying's level, when the level was set,
   `vol_range` (the least and most a set may take now), and `min_set_interval_ms`.
2. It reads the source's newest one-minute reading, and rejects one older than `max_age`.
3. It will not sign a reading further than `sanity_margin_bps` outside the underlying's limits, or
   `max_jump_bps` from a level that still prices. It then pages `binary_vol_source_implausible`.
4. It clamps any other reading into `vol_range`, waits out `min_set_interval_ms` since the last set,
   and signs the reading.

A notice can drop an underlying from the parameters. That underlying keeps its `vol_range` while
strikes on it are listed, since they stay quotable under the model they were listed with. The worker
therefore goes on setting its level until they expire.

An underlying with a range and no source currency in `[binary_vol]` is logged and left unset, and
its level lapses.

A reading beyond the steps is reached over several sets, one every 30 seconds, as the steps allow. A
pass runs every `interval`, and sooner when a level's staleness leaves less than three sets' time. A
failed pass retries after one second, then two, doubling up to `interval`.

The worker keeps no state of its own. The level and the time it was set are the trading server's,
read at each pass, so a restarted worker resumes where the log is.

The configuration is `[binary_vol]`, which `config/benchmark-publishers.toml` carries for the
releases:

| Key | Meaning |
| --- | --- |
| `source` | The source's volatility index endpoint, the official HTTPS address the configuration check names. |
| `interval` | How often a pass runs, at most 3 minutes. |
| `timeout` | One source request's deadline. |
| `max_age` | How old the source's newest reading may be. Default 10 minutes. |
| `sanity_margin_bps`, `max_jump_bps` | The limits in step 3. Defaults 2000 and 3000. |
| `[[underlyings]]` | Each underlying's `market` id and the source's `currency` for it. |

Deploy the worker as the benchmark worker is deployed, with these parts:

- its own service, on a host of its own;
- `OPERATOR_KEY_FILE` for that process alone, and the trading server's pin;
- an alert outbox of its own, in a directory named after the trading server's outbox directory with
  `-binary-vol-worker` added. That directory must be creatable, writable and persistent on the
  worker's host.

As with the benchmark worker, a production configuration gives it no webhook. Its alerts therefore
appear only in its own log, so watch that log.

## When `binary_vol_stale` fires

The alert fires once for each underlying whose level is missing or has lapsed, whether or not
strikes are listed. That covers each underlying that the protocol parameters name. It also covers
one that a listed strike is quoted under after a notice dropped it.

The alert resolves only when a level that prices is set, or when neither the parameters nor a listed
strike name the underlying. Its `market` field names the underlying. It fires at a start with no
level set, until the worker's first set.

1. Check that the trading server is sequencing, as
   [Restart and recovery](restart-and-recovery.md) describes. A level cannot be set while the trading
   server is stopped or held.
2. Check that the worker is running and its log. Its alerts name the cause:

   | Alert | Cause | What to do |
   | --- | --- | --- |
   | `binary_vol_sync_failed` | The source, the trading server or the engine rejected the worker's request, and the message says which. The worker retries. | Check the source's address and the worker's host. If the engine rejected a level, read its reason against `vol_range`. |
   | `binary_vol_source_implausible` | The source reads a level the worker will not sign. It signs nothing for that underlying until the source reads plausibly. | Compare the reading with the venue's own page. If the source is wrong, set the level by hand below. |

3. While the source fails, set the level by hand, within the range that `GET /v1/binaries` shows.
   That keeps trading until the source returns. **Changes the live system.** The owner must approve
   each hand-set instruction, because it moves the price of every strike on the underlying. Have the
   exact command ready when you ask.

   ```shell
   curl -sf $API/v1/binaries | jq -c '.underlyings[] | {market, symbol, volatility, vol_range}'
   $ENGINE admin --config $CONFIG --node $API --pin $PIN set-binary-vol <market> --level-bps <bps>
   ```

   `<bps>` is the level that applied before it lapsed, or the nearest level inside `vol_range`. The
   instruction has been applied when the last line is `[{"type":"admin_applied"}]`. If the engine
   rejected it, the command ends with `Error: the engine rejected the command: <reason>`, and the
   level is unchanged.

   Set the level again at least every third of `shortest_staleness_ms`, and no sooner than
   `min_set_interval_ms` after the last set, until the worker works again. Stop the worker first if
   it is running, since it signs a level of its own every pass.

4. Confirm that the strikes trade again:

   ```shell
   curl -sf $API/v1/binaries | jq -c '.underlyings[] | select(.market == <market>) | [.expiries[].strikes[] | .tradable] | unique'
   ```

   The output is `[true]`.

## When the index leaves the ladders' band

The caps' ceilings and the settlement window hold for a band of index prices around the one that the
study derived them at. The band is in `research/options-calibration/results/binary_rules.json`
(`spot_band_low_usd` and `spot_band_high_usd`).

When BTC-USD or ETH-USD leaves its band, derive the ladders and caps again at the current price. Use
the study's `ladder` stage, given each underlying's price with `--spot`, then its `binrules` and
`binproposal` stages, as [the study's README](../../research/options-calibration/README.md) gives
them.

The result is a proposal. The new values reach the engine only through a notice of seven days or a
vote, as the other trading settings do, and apply to ladders listed after them. The week's dailies
keep the step that they were listed with until the next weekly is listed.

## How to tell it is resolved

`GET /v1/binaries` shows `prices: true` for each underlying, and `binary_vol_stale` has resolved.

**When to escalate.** If a level is rejected each time, or the owner cannot be reached before an
expiry's cut-off, tell the owner. A lapsed level never changes a settlement.
