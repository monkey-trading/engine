<!-- prose-check -->
# Feed and custody failures

Use this runbook when a service outside the enclave that the trading server depends on fails. The
services are these:

- a price feed;
- a source of benchmark rates;
- the trusted time servers;
- a custody RPC provider;
- the checkpoint endpoint;
- the access source.

Each of these fails closed. A market with no price executes nothing. A custody quorum that disagrees
credits nothing. A clock that cannot be trusted timestamps nothing. None of these failures loses an
instruction that the log has recorded. Commands, configuration keys and their output call a running
trading server a node.

- [Price feeds](#price-feeds)
- [Benchmark rates](#benchmark-rates)
- [Trusted time](#trusted-time)
- [Custody RPC providers](#custody-rpc-providers)
- [Checkpoint endpoint](#checkpoint-endpoint)
- [Availability challenges](#availability-challenges)
- [Price challenges](#price-challenges)
- [The access source](#the-access-source)
- [How a price exists](#how-a-price-exists)

The steps use the shell variables that [Variables](reference.md#variables) sets up.

**Every configuration change in this runbook is a new release.** The venues, symbols, providers,
endpoints and relayers are in the configuration file. The file's hash is part of the release's
identity, and a running trading server cannot change them. Plan a replacement as an upgrade, as
[Deploy and rollback](deploy-and-rollback.md) describes, not as a quick fix.

## Price feeds

A market has a price only while enough of its venues quote it, recently and in agreement, as
[How a price exists](#how-a-price-exists) describes. Start with
[Find what is down](#find-what-is-down), which matches each feed alert to its cause.

### Find what is down

Use this procedure when a feed alert fires, or when a market that should be open has no price.

1. List each market's pricing state from the metrics:

   ```shell
   curl -s http://<metrics host>:9464/metrics | grep -E '^engine_market_priced'
   ```

   `<metrics host>` is the address of the trading server's metrics listener. Each line reads `1` for
   a market with a usable price and `0` for a market without one.

2. List the markets that are open:

   ```shell
   curl -sf $API/v1/markets | jq -r '.[] | select(.open) | "\(.id) \(.symbol)"'
   ```

   An open market whose `engine_market_priced` reads `0` is the `market_no_price` case, which
   [A market has no price](#a-market-has-no-price-market_no_price) covers.

   A market's `mark` in `/v1/markets` is the last stored price, and it remains after live pricing
   is lost. A missing `mark` therefore shows only that a market has never had a price.

3. Match the firing alerts to their cause:

   | Alert | Level | Meaning | What to do |
   | --- | --- | --- | --- |
   | `venue_feed_down` | Warning | A connection to a venue or a data vendor is down, and the trading server reconnects with a backoff from `reconnect_min` to `reconnect_max`. For CME Group, the alert also fires on a reconnect that has no bearer token to connect with. Its fields are `venue` and `feed`. | Check the vendor's status page and the account's plan, key, entitlement and connection limit. For CME Group, see [CME Group's feed](#cme-groups-feed). For Alpaca, see [Alpaca's feed](#alpacas-feed). Nothing needs to be done on the trading server. |
   | `venue_symbol_silent` | Warning | A symbol has had no fresh quote for `feeds.venues.timeout` while its market is open. The trading server subscribes to the symbol again, and again after each further `feeds.venues.timeout` of silence, with a backoff from `reconnect_min` to `reconnect_max`, until the symbol quotes. On Coinbase, the symbol is subscribed again alone on its connection each time, so the other symbols keep quoting. On other venues, the connection is replaced, which costs each of its other symbols a reconnect. | Check that the symbol is still the vendor's, since a ticker or contract may have changed. A wrong symbol is a configuration fix. |
   | `venue_stale` | Warning | A venue has kept sending a symbol's books that were already too old to count when it sent them, for 2 seconds, or for `feeds.venues.timeout` if that is shorter. The venue is streaming that symbol from behind, and the message gives the age. The symbol is subscribed again at once, on Coinbase first alone on its connection and then on a new connection. It is subscribed again after each further 2 seconds of such books, with a backoff from `reconnect_min` to `reconnect_max`. The alert resolves at the next book young enough to count. Its fields are `venue`, `feed`, `symbol` and `market`. | Check the venue's status page. While the other source quotes, nothing needs to be done on the trading server, but the market has no price until this source is current. |
   | `venue_token_failed` | Warning | CME Group's token endpoint failed or rejected a request for a bearer token. While the connection's current token has life left, the feed still prices. The alert resolves at the next request the endpoint grants. Its fields are `venue` and `feed`. | See [CME Group's feed](#cme-groups-feed). |
   | `venue_message_refused` | Warning | The trading server rejected a vendor's message because it was malformed or unknown, or CME Group or Alpaca rejected a login or a subscription. The alert fires at most once a minute, with a count. For a venue that holds no credential, the message is quoted in part. A venue may hold one, such as Alpaca, CME Group or Massive. Its message could then echo the credential, so the message is identified by its length and a prefix of its SHA-256. | Read the reason and the excerpt, or tell messages apart by their hashes. A change in a vendor's format needs a new release of the trading server. For rejections by CME Group, see [CME Group's feed](#cme-groups-feed). For rejections by Alpaca, see [Alpaca's feed](#alpacas-feed). |
   | `venue_clock_ahead` | Warning | A venue's timestamps are well ahead of the server's clock. | Check `clock_drift` and the [trusted time](#trusted-time) alerts. Quotes ahead of sequenced time are rejected, and `prices_rejected` fires with the reason `quote_ahead`. |
   | `venue_delayed` | Warning | A connection's pings show that its stream may be further behind than `feeds.venues.max_delay`. What it reads then counts as no quote, and a market that needs that venue has no price. The alert resolves when a frame next counts. Its fields are `venue` and `feed`. | Check the network path to the venue, and the host's load. If the path is healthy, the host may be holding the stream back, as [Incident response](incident-response.md) describes. |
   | `prices_rejected` | Warning | The engine rejected a price update. The `reason` is one of `unknown_market`, `malformed_quote`, `quote_ahead`, `market_closed`, `contract_not_taken`, `source_not_listed` or `other`. | For `contract_not_taken` on a futures market, see [Futures markets](#futures-markets). For `source_not_listed`, the quote came from a source that the market's listing does not name for it. See [Listed sources](#listed-sources). |
   | `feed_source_mismatch` | Critical | A connection quotes a market under a source that the market's listing names, but under another product or contract symbol. Its quotes would be another instrument's prices under a name the engine accepts, so the trading server withholds them. The market may have no price meanwhile. The alert names the market, the source, the listed symbol and the connection's symbol. It resolves when they agree. On a new log, the same alert stops the start before anything is sequenced. | Follow [Listed sources](#listed-sources). |
   | `feed_source_unnamed` | Warning | A connection quotes a market under a source that the market's listing does not name, so its quotes are held back. | Follow [Listed sources](#listed-sources). |
   | `feed_source_unconnected` | Warning | A production build has no connection quoting a source that a market's listing names. The alert's fields are `market` and `venue`. | Follow [Listed sources](#listed-sources). |
   | `market_no_price` | Critical | An open market that a feed prices has had no usable price for `alerts.no_price_after`, which is 5 seconds in the template. The time counts from trusted time's first sample of the run. | Follow [A market has no price](#a-market-has-no-price-market_no_price). |
   | `market_unfed` | Warning | No configured feed prices the market, so it cannot be traded. It never raises `market_no_price`. | This is expected only for a market that has not been given a feed. Otherwise it is a gap in the configuration. |
   | `sequencer_stalled` | Critical | The sequencer answered no monitor sample for `alerts.no_price_after`. | Follow [Restart and recovery](restart-and-recovery.md). |

### A market has no price (`market_no_price`)

Use this procedure when `market_no_price` fires. An open market has had no usable price for
`alerts.no_price_after`. No order in the market can be executed, including an order that closes a
position. Positions in it that fall below the close-out level wait until the market has a price
again.

1. Read which sources are missing from the alert's text, which says, for example,
   `only 1 fresh sources, need 2`. Match the missing sources to `venue_feed_down` or
   `venue_symbol_silent` for that market.

2. Check the market's calendar. A market that is closed on its calendar is not a fault, because the
   alert covers open markets only.

   Then check whether the venue announced a closure for today. A calendar change closes a listed
   market only from seven days after it is logged. A closure announced less than seven days ahead
   therefore cannot go on the calendar, and the alert fires for the length of such a closure.

   Once the venue's announcement confirms the closure, the alert is expected. Go to step 5, and add
   the closure to the calendar only for dates at least seven days ahead.

3. If one vendor is down, wait for its connection to reconnect. Meanwhile, check the vendor's status
   page, and check your account with the vendor.

   The vendor may be down for a long time. The owner then decides whether to ship a release that
   prices the market from another source, which is a configuration change, or to leave the market
   without a price. The books are safe either way, because a position in a market with no price
   waits.

4. If both sources quote but disagree by more than the market's divergence limit, the engine rejects
   the price on purpose. Compare the two quotes.

   **Do not widen `max_divergence_bps` to make the alert go away.**

5. Consider making the market reduce-only while it has no price, so that no new position is opened
   the moment it has a price again, as [Make markets reduce-only](reduce-only.md) describes. That
   decision is the owner's, and it is not required.

**How to tell it is resolved.** The alert resolves, and `engine_market_priced` reads `1` for the
market.

**When to escalate.** Tell the owner when a vendor will be down for long enough that a release, or a
market left without a price, has to be decided.

### A crypto venue is down or quiet

Use this procedure when `venue_feed_down`, `venue_symbol_silent` or `venue_stale` names Coinbase or
Kraken, or when `market_no_price` fires for BTC-USD, ETH-USD or SOL-USD.

BTC-USD, ETH-USD and SOL-USD, markets 1, 2 and 3, are priced from Coinbase and Kraken only, with
`min_sources = 2` and `max_age_ms = 1000`. If either venue goes down on all of its connections, all
three markets have no price. No order can be executed, and no position can be closed out, until the
venue is back. Trading in those markets therefore stops.

Each venue is read on two connections, and each venue's two connections count as one source.
Coinbase is read on Advanced Trade and on Exchange, whose venue is `coinbase_exchange`. Kraken is
read on two connections to its v2 feed. One connection failing costs nothing, because the engine
holds the later-timestamped of a source's quotes.

A book that does not change is kept quoting by the connection's pings for about five seconds after
its last change. It is kept quoting for about a second once the venue stops answering the pings. A
symbol whose book shows no change for more than about six seconds therefore stops its own market.

A venue can also stream one product minutes behind, while the others on the same connection are
current. `venue_stale` then names the product and the age of its quotes. The trading server
subscribes to the product again alone, then on a new connection if it stays stale. It repeats this
with a backoff until the product is current.

**This is the failure to watch most closely.** BTC-USD and ETH-USD charge 1% margin on the first $2
million of a position. That allows leverage of 100 times at volume tier 0. A tier's margin discount
allows more, up to about 117 times at tier 3.

At 100 times, a position reaches its close-out level, half of its margin, about 0.5% from its entry.
It loses more than its balance after a move of about 1%. Close-outs use the market's own bands, so
at about 117 times the account loses more than its balance after a move of about 0.85%. Any loss
beyond an account's balance falls on the house, the account that takes the other side of every
trade, and `bad_debt` fires.

While a market has no price in a fast move, nothing in it can be closed out. When the price
returns, the whole gap is taken at once. Read the current margin terms from `margin_tiers` in
`/v1/markets`.

You can see the outage in these signs:

- `venue_feed_down` or `venue_symbol_silent` fires as a Warning, naming the venue;
- `market_no_price` fires as a Critical after `alerts.no_price_after`;
- `engine_market_priced{market="1"}`, `{market="2"}` and `{market="3"}` read `0`;
- executions in the three markets stop. A market's `mark` in `/v1/markets` remains after live
  pricing is lost, so it does not show that the market has a price.

1. Make BTC-USD, ETH-USD and SOL-USD reduce-only at once, as
   [Make markets reduce-only](reduce-only.md) describes.

   **Changes the live system.** The owner must approve the administrative instruction and its scope.

   Reduce-only stops new risk from the first execution after the price returns. It closes nothing,
   and nothing can be closed while there is no price.

2. Find out which venue is down, and why. Check the venue's status page, your account or IP limits
   with the venue, and DNS and outbound traffic from the host. The trading server reconnects by
   itself, with a backoff from `reconnect_min` to `reconnect_max`, which is 30 seconds in the
   template.

3. Tell the owner the time the market lost its price, the venue, and the house's net asset value,
   which is `nav` in `/v1/house`:

   ```shell
   curl -sf $API/v1/house | jq .nav
   ```

There are three things that you cannot do during the outage:

- You cannot set or override a price. No instruction does.
- You cannot lower `min_sources` or `max_age_ms`, or add a third source, as a quick fix. The venues
  are in the configuration, so a change to them is a new release, as
  [Deploy and rollback](deploy-and-rollback.md) describes. The price rules are market settings that
  the owner changes by an administrative instruction.
- You cannot close positions, or force a close-out, without a price. Raising the stress floor does
  not help either, because it widens the spreads on prices that do not exist.

**How to tell it is resolved.** `engine_market_priced` reads `1` for all three markets, and the
alerts resolve. Then lift reduce-only, as
[Resume normal trading](reduce-only.md#resume-normal-trading) describes.

**When to escalate.** The books are safe throughout. What is at stake is the house's exposure to the
price gap. Keep the time the price returned, and any `bad_debt` pages after it, for the owner.

### Futures markets

Use this procedure when `futures_roll_overdue` or `futures_last_contract` fires, or when
`prices_rejected` fires with the reason `contract_not_taken` on a futures market. An index or
commodity market is priced from its front futures contract, and rolls onto the next contract at the
time its listing names.

- **`futures_roll_overdue` (Warning).** The roll time has passed, and no price gap between the two
  contracts has been recorded. The roll records the gap between the two contracts' prices, so it
  needs quotes for the next contract. Check the feeds that quote the **next** contract.

  If the front contract has stopped being quoted first, the market has no price until the front has
  had none for seven days, including closed hours. The market then rolls onto the next contract at
  its first quote past the roll time, from its last mark. The seven days count only while a next
  contract is listed, and start again whenever the next contract changes.

- **`futures_last_contract` (Warning).** The market is priced from the last contract that its
  listing names. Before that contract expires, the owner lists the next contract.

  A next contract may be listed after the current one has stopped being quoted. The market then has
  no price for at least seven days from the listing, until the next contract quotes past its roll
  time. That holds however long the current contract has been silent.

  1. Check that the vendors' symbols for the new contract are in the configuration. If they are not,
     adding them is a new release.

  2. Write a file holding the keys of a `[[genesis.markets]]` entry, without the table header, with
     the market's whole specification and the new `contracts`. Its `sources` map the new contract
     to the symbol each source quotes it under, as the configuration's symbols do.

  3. Send the listing:

     ```shell
     $ENGINE admin --config $CONFIG --node $API --pin $PIN upsert-market <market.toml>
     ```

     `<market.toml>` is the file from step 2. The last line of the output is
     `[{"type":"admin_applied"}]`.

     **Changes the live system.** The owner must approve the exact specification.

     The listing applies at once only when all of these hold:
     - the market has no open positions;
     - the listing keeps every contract from the one that the market prices from on, each under its
       name and at its roll time;
     - the listing adds contracts only after the last;
     - the listing keeps the market's sources as they are.

     Any other change of contracts, including adding one to a market that has open positions,
     applies only from seven days after a listing notice naming the new contracts. Give the notice
     with `announce-listing <market> --contracts-from <market.toml> --effective-at <time>`.

     A market whose listing names its sources maps each contract to them. A listing that adds a
     contract therefore changes the sources too, which applies only from seven days after a notice
     naming them. Add `--sources-from <market.toml>` to the same notice.

     Send the listing within seven days of `<time>`. After that the notice lapses, and the change
     needs a new notice.

  **For a market that has open positions, or whose listing names its sources, give the notice at
  least seven days before the current contract's roll time. Otherwise the market has no price once the
  current contract expires.**

  While parameter votes govern, as [Parameter votes](operator-candidate.md#parameter-votes)
  describes, the engine rejects this instruction from the operator. The members of the rotation set
  propose the new listing as a normal vote instead, which applies seven days after the engine logs
  it.

  **Propose the new listing at least seven days before the current contract's roll time, plus the
  time the vote takes to pass. Otherwise the market has no price once the current contract
  expires.**

- **`prices_rejected` with `contract_not_taken`.** A quote arrived for a contract that the market is
  not taking. This is expected around a roll. If it persists, the feed's symbols and the listing's
  contracts disagree.

### Listed sources

Use this procedure when `feed_source_mismatch`, `feed_source_unnamed` or `feed_source_unconnected`
fires, or when `prices_rejected` fires with the reason `source_not_listed`.

Each market's listing names the sources that it takes quotes from. For each source, the listing gives
the source's symbol for the market, or for each futures contract. The trading server holds each
connection to the current listing. It also checks each quote again as it records it.

A listing notice, or a passed vote that waits to apply, counts as naming the sources that it names.
A connection added to match one waits without an alert until the relisting. A relisting applies only
seven days after its notice, or seven days after the engine logs the vote that passed it. Change the
connections within that time, in a release that the owner approves.

1. Read the market's current listing:

   ```shell
   curl -sf $API/v1/markets | jq '.[] | select(.id == <market>) | .sources'
   ```

   The output lists each source's `name` and `product`, and for a futures market its `contracts`.

2. Read any change that waits for the market:

   ```shell
   curl -sf $API/v1/house/state | jq '.listing_notices["<market>"], .governance'
   ```

   A notice is `null` when there is none. The `governance` field is absent while no vote governs.

3. Find the alert's case, and take its action:

   | Alert | Cause | Action |
   | --- | --- | --- |
   | `feed_source_mismatch` | A connection quotes a source that the listing names, but under another symbol. The connection's quotes for the market are withheld, and the market may have no price. | When the listing is right, correct the connection's symbol in a release. When the vendor has renamed the instrument, follow [Rename a source's symbol](#rename-a-sources-symbol). |
   | `feed_source_unnamed` | A connection quotes a source that the listing does not name, and no waiting change names it. Its quotes are held back. | When a relisting dropped the source on purpose, remove the connection in a release. Otherwise give a listing notice that names the source. |
   | `feed_source_unconnected` | No connection quotes a source that the listing names. | Add a connection for the source in a release, or give a listing notice that drops the source. |
   | `prices_rejected` with `source_not_listed` | A quote came from a source that the listing does not name for its instrument. | Find the connection of that venue, and check it as for `feed_source_unnamed`. |

On a new log, a configuration whose connections contradict its own genesis listings stops the start
with `feed_source_mismatch` before anything is sequenced. A production build also stops the start
when a listed source has no connection.

**How to tell it is resolved.** The alert resolves, and `engine_market_priced` reads `1` for the
market.

**When to escalate.** Tell the owner when a correction needs a listing notice or a vote, or when the
market has no price until a release.

#### Rename a source's symbol

1. Give a listing notice that names the source's new symbol, with `--sources-from`:

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN announce-listing <market> \
     --sources-from <market.toml> --effective-at <time>
   ```

   While votes govern, the members of the rotation set propose the relisting as a normal vote
   instead.

2. Within the seven days, add a second connection to the venue that quotes the new symbol, beside
   the old one. The second connection needs a URL of its own, as Kraken's second connection's
   `?connection=2` gives it. The old connection keeps the market priced, and the new one waits
   without an alert.

   A vendor whose plan allows no second connection is changed in a release that starts just after
   the relisting applies. The source's quotes are withheld between the two.

3. Send the relisting once the notice's time has come, or let the vote apply. The old connection is
   then withheld under `feed_source_mismatch`, and the new one prices the market.

4. Remove the old connection in a release.

### CME Group's feed

Use this procedure when `venue_token_failed` fires, or when `venue_message_refused` or
`venue_feed_down` names CME Group, whose venue is `cme`.

The launch configuration has no CME Group connection. Markets 20 to 22, 25 and 30 to 32 are priced
from Massive's futures feed alone. These alerts therefore do not fire on a launch trading server.
For those markets, `venue_feed_down` naming Massive means no price at all, because `min_sources = 1`
and Massive is their only source.

This procedure applies only to a development trading server whose configuration adds a CME Group
connection. A production build refuses such a configuration when it loads it, because nobody has
measured whether CME Group's ping replies stay behind the quotes it sent before them.

A CME Group connection's handshake carries a bearer token. The trading server fetches the token from CME
Group's token endpoint with the API ID and its password. Those are the delivered secrets that the
connection's `oauth` names. Without both secrets, the connection stays off under `secret_missing`.

Three quarters of the way through a token's life, the trading server fetches the next token while
the connection streams. It opens a second connection with that token, and switches to the second
connection once it is subscribed. CME Group's quotes therefore continue, and the switch raises
nothing.

If the second connection fails, the first streams on. The trading server tries again with a new
token after a backoff, until the first connection's token expires.

Match the alert to its case:

- **A failed or rejected request for a token.** The first failure raises `venue_token_failed` with
  `venue = "cme"`. It gives the endpoint's answer by its HTTP status and OAuth error code, such as
  `token request refused (401 Unauthorized): invalid_client`. The endpoint's own text is not logged.

  While the connection's token still has life, the feed keeps pricing, and retries the request with
  a backoff. The alert therefore gives warning before the token expires. CME Group's tokens last 30
  minutes, and are refreshed at three quarters of their life, so the warning comes about seven
  minutes ahead.

  Once the token expires, the connection ends. The reconnect, having no token, also raises
  `venue_feed_down`. The next request that the endpoint grants resolves the alert.

  1. Check that the API ID is entitled to the data.
  2. Check that the delivered values are for CME Group's production environment, because CME Group
     issues them for each environment separately.
  3. If the values are wrong, deliver new ones, as [Secrets](key-recovery.md#secrets) describes. The
     trading server takes them at its next restart.

- **A rejected login.** CME Group answers `LOGINERR`. `venue_message_refused` fires with
  `login refused`, followed by `venue_feed_down`, as above. Each new attempt at a token switch
  fetches its own token. So does each reconnect, except one that opens with a token that a switch
  fetched ahead.

- **A rejected subscription.** CME Group answers `SUBSCRIPTION_ERROR`, and `venue_message_refused`
  names each error's code, such as `subscription refused: ERROR_400`. CME Group's message text is
  not logged. The connection is replaced once it has gone `feeds.venues.timeout` without a fresh
  quote.

  The trading server subscribes to each product whole, and ignores the contracts that no symbol
  names. A contract that CME Group has delisted therefore cannot cause the rest to be rejected.

  A symbol names a contract by its product code and period, such as `ES:202612`. A wrong symbol is a
  configuration fix, which is a new release.

  CME Group's documentation lists the codes `ERROR_400`, `ERROR_401` and `ERROR_403`, and does not
  define the last two. Take those to CME Group with the API ID. The trading server subscribes to a
  connection's products in one request. A rejection over one exchange's entitlement can therefore
  cost every product on the connection.

- **A rejected top of book.** A `TOB` message is rejected whole in two cases. It may name a
  configured contract under an instrument that is not the contract's outright, such as a calendar
  spread sharing its period (`ESZ6-ESH7`). Or it may name a contract twice.

  `venue_message_refused` names the contract and the message's length and hash. The trading server
  accepts no price from the message. Take the time and the contract to CME Group.

  A future of a subscribed product whose `periodCode` is not of the form `YYYYMM` is rejected in the
  same way, naming the product. CME Group's own message examples send no such future. Such a
  message is therefore a shape that CME Group's field table does not promise.

**How to tell it is resolved.** The alerts resolve.

**When to escalate.** Take rejections with undefined codes, and rejected top-of-book messages, to
CME Group with the API ID.

### Alpaca's feed

Use this procedure when `venue_message_refused`, `venue_feed_down` or `venue_symbol_silent` names
Alpaca.

Markets 40 to 59, the US shares, are priced from Alpaca's consolidated feed, `/v2/sip`, alone, with
`min_sources = 1`. On Alpaca's Algo Trader Plus plan, that feed carries the quotes of every US
exchange. While Alpaca is down, the shares have no price, and no second source checks an Alpaca
quote.

An Alpaca connection logs in with the API key ID and the secret key. Those are the delivered secrets
that its `key_pair` names. A development build may name environment variables instead.

Without both secrets, the connection stays off under `secret_missing`, and the shares have no
price.

Alpaca's errors are logged by their code and Alpaca's meaning for the code, such as
`error 402: auth failed`. Alpaca's own text is not logged.

Match the alert to its case:

- **A rejected login.** `venue_message_refused` fires with `error 402: auth failed`,
  `error 404: auth timeout` or `error 409: insufficient subscription`, followed by `venue_feed_down`
  as the trading server reconnects with a backoff.

  1. Check that the delivered values are the account's live keys.
  2. Check that the account's plan includes the consolidated feed, which is Algo Trader Plus. Alpaca
     rejects the login for a plan without it.
  3. If the values are wrong, deliver new ones, as [Secrets](key-recovery.md#secrets) describes. The
     trading server takes them at its next restart.

- **`error 406: connection limit exceeded`.** An Alpaca account streams on one connection at a
  time, and another process holds a connection with the same keys. Find and stop the other process.
  It may be one of these:
  - a second trading server;
  - a test client given the production keys;
  - the trading server's own earlier connection that Alpaca has not yet seen close, which a
    reconnect outlasts.

  **Never give the trading server's keys to anything else.**

- **A rejected subscription.** Alpaca answers `error 405: symbol limit exceeded` or
  `error 410: invalid subscribe action for this feed`. Or it confirms a subscription that leaves
  symbols out, as in `the subscription confirms quotes for 18 of 20 symbols`.

  The connection stays up. While the market is open, each symbol that the connection does not quote
  raises `venue_symbol_silent` after `feeds.venues.timeout`. The connection is then replaced in
  order to subscribe again. Check the plan and the symbols. A wrong symbol is a configuration fix,
  which is a new release.

- **A rejected quote.** A quote is rejected alone when its prices, sizes or time do not parse, or
  when it is for a symbol that the connection did not subscribe to. The other quotes in Alpaca's
  message are read. `venue_message_refused` names the reason and, for a configured symbol, the
  symbol.
- **An empty side.** A side of a quote with a zero price and a zero size quotes nothing. That quote
  gives no book, and raises no alert.

- **A market closure.** Alpaca documents no heartbeat, and what it sends overnight and at weekends
  has not been measured. Once its subscription is confirmed, a connection whose markets are all
  closed stays up with no read deadline. Pings still end a dead connection.

  At each market open, the connection has a whole `feeds.venues.timeout` from the open. A connection
  that is still silent then raises `venue_symbol_silent`, and is replaced with `venue_feed_down`. A
  login or subscription that stalls through a closure is replaced, as it would be at any hour.

**How to tell it is resolved.** The alerts resolve, and `engine_market_priced` reads `1` for markets
40 to 59 while their exchange is open.

### Tightening `max_age_ms`

Use this procedure when the owner has decided to shorten a market's `max_age_ms`, the age beyond
which a quote stops counting towards the market's price.

The engine checks the change, when it is sequenced, against the quotes that the market holds.

- **When the check applies.** The engine checks the change only while the market has open
  positions, or while a market quoted in the currency that it converts has open positions. The
  change then applies only if those quotes, at their age at that moment, still price the market
  under the shorter limit.
- **The rejection.** Otherwise the engine rejects the change with
  `has open positions and would have no price under the price rules of market`. The rejection names
  the market that would have no price: the market being changed, or a market that converts at it.
- **Reduce-only.** The engine rejects the change whether or not those markets are reduce-only.

A venue's quote keeps the venue's own timestamp, and the feed's repeat rule only delays a repeat of
an unchanged price. A quiet mid price therefore leaves quotes older than a tighter limit, even while
the venues are healthy.

A tightening applies only from seven days after a listing notice that names the new price rules,
or by a vote, whether or not the market is reduce-only. The change must be signed within seven days
of the notice's time. After that the notice lapses, and the change needs a new notice.

Undoing a tightening is a loosening. A loosening also applies only seven days after a notice of its
own, or by a vote, and never beyond the market's launch rules. Tighten only what the owner accepts
for at least seven days.

Parameter votes govern while rotation is on and a current rotation set has members, as
[Parameter votes](operator-candidate.md#parameter-votes) describes. While they govern, the engine
rejects the operator's `upsert-market` and its listing notices.

- **Each change in the steps below** is then proposed as a normal vote. The vote applies seven days
  after the engine logs it, and is checked against the quotes that the market holds at that time.
- **The vote's seven days are its notice,** so step 1 is left out.
- **A voted change that the engine rejects at that time is spent,** and `proposal_rejected` fires.
  It cannot be signed again. Only a new proposal, with its own seven days, can make the change.
- **Each step of a stepwise cut** is a vote of its own.

1. Give notice of the tighter price rules:

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN announce-listing <market> \
     --price-rules-from <spec.toml> --effective-at <time>
   ```

   `<spec.toml>` is the market specification carrying the tighter price rules. `<time>` is in RFC
   3339 form, at least seven days after the notice is logged. The last line of the output is
   `[{"type":"admin_applied"}]`.

   Wait until `<time>` before the next step, and sign the change within seven days of `<time>`.
   After that the notice lapses, and the change needs a new notice.

   **Changes the live system.** The owner must approve the notice.

   **A listing notice replaces the market's pending notice, whatever that notice names.**

2. Check that the market is open and has a price, which is when `engine_market_priced` reads `1` for
   it, as [Find what is down](#find-what-is-down) shows. A closed market holds old quotes, and every
   tightening is rejected until it opens.

   `market_no_price` fires only after `alerts.no_price_after`, so its silence proves nothing.

3. Sign the change with `upsert-market`, as [Futures markets](#futures-markets) shows.

   **Changes the live system.** The owner must approve the exact specification.

   If the engine rejects the change, wait for the venues to quote again, which moves the mid price
   or triggers the repeat, and sign the same change again.

4. For a large cut, tighten in steps. Sign each step after the venues have quoted again, so that
   each step still prices the market from quotes that arrived after the previous step. Each step
   needs a notice of its own, naming that step's rules, so a cut in steps takes seven days a step.

   **Changes the live system.** Each step is its own notice and `upsert-market`, and the owner must
   approve the exact specification of each.

5. Wait for a monitor sample taken after the change. The gauge samples once a second, and keeps its
   last value when a sample times out. A `1` read at once can therefore describe the previous limit.

   Then check that `engine_market_priced` reads `1` for the market that you changed, and for each
   market that converts at it **and is open**. A market closed on its schedule reads `0` whatever
   the limit, so check such a market at its next session. The `mark` in `/v1/markets` remains after
   pricing is lost, so it proves nothing.

   If an open market reads `0` while its venues quote, the previous limit can return only as a
   loosening. In that case, give notice of it as in step 1, and sign it with `upsert-market` within
   seven days of the notice's time.

   **Changes the live system.** The owner must approve the restore.

If the change is still rejected once the venues have quoted again, the quotes that the market
receives do not meet the shorter limit. Keep the current limit, and tell the owner. Making a market
reduce-only does not let the change through, so no market with open positions is left without a
price.

**How to tell it is resolved.** The change has applied, and `engine_market_priced` reads `1` for the
market and for each open market that converts at it.

## Benchmark rates

Use this procedure when one of the benchmark alerts below fires. Financing uses dated benchmark
rates, which a separate worker signs and sends, as
[The benchmark worker](deploy-and-rollback.md#the-benchmark-worker) describes. Benchmark rates do
not affect prices.

Each daily rollover takes the latest rate observed on or before its local date, and weekdays here
are Monday to Friday. A failed fetch from a publisher keeps every rate already sequenced. It still
counts as attempted, so it holds back neither the other benchmarks nor a start.

| Alert | Level | Meaning | What to do |
| --- | --- | --- | --- |
| `benchmark_fetch_failed`, `benchmark_sync_failed`, `benchmark_schedule_watch_failed` | Warning | A fetch from a publisher, or a call to the trading server, failed. The worker retries by itself. | Check the publisher's endpoint and the worker's host. |
| `benchmark_rate_refused` | Warning | A basis point (bps) is one hundredth of one percent. A published rate is more than 300 bps a day away from the applied rates next to its date, or it differs from a date already applied. The worker leaves the rate out and signs the rest, so nothing else waits on it. Financing goes on at the last applied rate. The limit grows with each day between the rate's date and the applied rates next to it, so a real move is accepted once it is within the limit. A revision of an applied date is never accepted. | Check the rate against the publisher. Signing the rate by hand is rejected for the same reason. |
| `benchmark_rate_stale` | Critical | At a rollover, the newest observed rate is older than five weekdays. Financing still applies. | Fix the worker and its fetch from the publisher. |
| `benchmark_rate_missing` | Critical | A benchmark has no observed rate, so no financing is charged on its markets. | Fix the worker and its fetch from the publisher. |
| `benchmark_rate_undated` | Critical | A legacy rate with no date still applies. | Fix the worker and its fetch from the publisher. |
| `benchmark_sync_pending` | Warning | The trading server is waiting for the worker's signed history before it catches up. | Start the worker, and see the steps below if the operator key is gone. |
| `benchmark_sync_skipped` | Warning | The registry installed an operator in place of the key that the log records. | See the steps below. |

For `benchmark_rate_stale`, `benchmark_rate_missing` and `benchmark_rate_undated`, the owner may set
a rate by hand as a last resort:

```shell
$ENGINE admin --config $CONFIG --node $API --pin $PIN set-benchmark-rate <benchmark> <annual bps>
```

`<benchmark>` is the benchmark's name, and `<annual bps>` is the rate in basis points a year. The
last line of the output is `[{"type":"admin_applied"}]`.

**Changes the live system.** This is an administrative instruction and a financing decision for
every holder of the benchmark's markets, and the owner must approve it.

When `benchmark_sync_pending` fires and the operator key is gone, no worker can sign:

1. If rotation is on, run the whole fallback that
   [When no standby qualifies](standby.md#when-no-standby-qualifies) describes. The registry
   installs an operator only while rotation is off. The installed operator runs a release whose
   configuration has rotation off. Only the timelock's `setCurrentRelease` names that release.
2. Once the registry's installation of another key is final, restart the trading server, as
   [Restart and recovery](restart-and-recovery.md) describes. The trading server then ends the hold
   at its first timestamp.

   **Changes the live system.** A restart needs the owner's approval.

When `benchmark_sync_skipped` fires, the registry has installed an operator in place of the key that
the log records, which the fallback presumes is gone. The installed key signs nothing until seven
days after the engine logs its mirror. Waiting for a snapshot of the rates would also hold back that
mirror, so the trading server sequences without one, and financing uses the last applied rates. The
alert resolves when a snapshot applies.

1. Read the effective time of the pending rotation:

   ```shell
   curl -sf $API/v1/operator | jq .pending_rotation
   ```

2. Once that time has passed, start the worker under the installed key. From then on, a hold waits
   for its snapshot.

## Trusted time

Use this procedure when a Roughtime alert, `clock_drift` or `host_clock_behind` fires.

The trading server takes its time from signed Roughtime readings from independent servers, not from
the host's clock. The first sample of a run sets its clock, and each later sample corrects it
([The enclave guest](../../docs/enclave.md#where-the-engines-time-comes-from)). Every timestamp is
checked against the readings.

Nothing is sequenced before the first sample of the run, so no market raises `market_no_price`
before it. Sequencing halts in two cases:

- a reading puts true time outside `time.max_drift` of the server's clock, which is 15 seconds in
  the template;
- no sample has arrived for 60 seconds.

A halt does not hold `market_no_price` back. Each market raises it while its feeds have not priced
it again.

| Alert | Level | Meaning | What to do |
| --- | --- | --- | --- |
| `roughtime_server_failing` | Warning | One server's queries keep failing. | Check the UDP network path to the server. A majority of the servers must agree, so one failing server uses up the slack. |
| `roughtime_server_disagrees` | Warning | One server signed a time outside the agreed sample. | Do not act on one server. If it persists, the owner may remove the server, which is a new release. |
| `trusted_time_no_sample` | Warning | No sample could be taken. | Check outbound UDP traffic to the servers, and the host's resolver. |
| `trusted_time_unavailable` | Critical | No sample arrived within the 60-second grace, and sequencing has halted. | As for `trusted_time_no_sample`. Sequencing resumes by itself when a sample arrives. |
| `host_clock_behind` | Warning | The server's clock has fallen a second behind monotonic time. A sample after a gap of over a minute can set it back, and a restart can start it behind the log's last timestamp. Timestamps keep monotonic time's pace, so quotes still age out. Markets may have no price until that gap drains, at 1% of the elapsed time. | If the alert resolves, nothing needs to be done. If it repeats, check the Roughtime servers' path for gaps, and read [Incident response](incident-response.md). |
| `wall_clock_unset` | Warning | The guest kernel would not let the trading server set its wall clock to the server's clock. Sequencing and prices are unaffected. The readers of the wall clock drift with it, about 3 minutes a day on the EPYC 8224P host. They include TLS certificate checks, the archive's upload signatures and alert timestamps. | Restart the trading server in a maintenance window. If it fires again, the image runs the engine without the right to set the clock. Read [Incident response](incident-response.md). |
| `clock_drift` | Critical | A reading puts true time outside the drift limit of the server's clock, or a timestamp is outside it, and sequencing has halted. The host's clock plays no part. | Check what the servers sign against an independent clock, and read [Incident response](incident-response.md). A majority of the servers, or the network to them, has moved the time. Sequencing resumes once the readings are within the limit again, and a restart sets the clock from the readings afresh. |

**How to tell it is resolved.** The alert resolves, and sequencing resumes by itself once a sample
arrives and the server's clock is within the drift limit.

## Custody RPC providers

Use this procedure when one of the custody alerts below fires.

The custody watcher reads the vault through at least three independently operated providers, listed
in `custody.evm.providers`. It accepts an answer only when a strict majority of the providers give
the identical answer, such as two of three or three of four. The watcher credits deposits and
releases principal for withdrawal from those answers, so a loss of the quorum stops crediting.
Trading continues.

| Alert | Level | Meaning | What to do |
| --- | --- | --- | --- |
| `custody_rpc_provider_failed` | Warning | One provider failed an operation. Its fields are `provider` and `operation`. | The quorum holds. Check the provider. With three providers, this uses up your last slack. |
| `custody_rpc_provider_disagreed` | Warning | One provider's answer differs from the quorum's. The provider is lagging, forked or wrong. | Compare the provider by hand, as [Quorum lost](#quorum-lost) shows. Do not ignore the alert for long, because it is also what a provider run by an attacker looks like. |
| `custody_rpc_quorum_lost` | Critical | No answer has a majority. When the alert's `quorum` field is `custody`, the deposit watcher's quorum, the alert is Critical and crediting is paused. When it names any other reader, the alert is a Warning, and only that reader is paused, as described below the table. | Follow [Quorum lost](#quorum-lost). For the operator list, see `operators_read_failed`. For the log-head read, see `log_head_read_failed` or `log_heads_startup_failed`. |
| `operators_read_failed` | Warning | The operator list, `GET /v1/operators`, cannot be read at a final block. No call to the registry's lens has a majority, or the chain or token is wrong, or the lens is inconsistent. The `operation` field names the call, which is `lens_registry`, `lens_overview` or `lens_candidates_<page>`. The route serves the last list until `custody.evm.finality_stalled_after`, and then answers 503. Nothing else is paused. | Check the providers as above, and check that `custody.evm.staking.registry.lens` is the `RegistryLens` beside the configured registry. A provider that caps the gas of an `eth_call` fails on the larger pages. |
| `custody_rpc_failed`, `custody_chain_unsettled` | Warning | A poll failed on a read, or the chain's answers are lagging. The watcher retries at every poll interval. | Look at the providers. If the alert lasts for `custody.evm.stall_critical_after`, `custody_deposits_stalled` follows. |
| `custody_chain_inconsistent` | Critical | The chain's answers contradict the configuration or the cursor. They name a different chain, vault or token, or a final block that moved back. | **Do not change anything.** This is not an outage. Call the owner. |
| `custody_deposits_stalled` | Critical | No vault deposit has been read for `custody.evm.stall_critical_after`. | Work through the rows above, because deposits are not being scanned. A deposit that a checkpoint covers and that stays uncredited this long also pauses withdrawals, as [Withdrawal stalls](withdrawal-stalls.md) describes. |
| `custody_deposits_lagging` | Critical | Deposit reads have trailed the final block for `custody.evm.stall_critical_after`. | The providers are slow or rate-limited, or the range of blocks per request, `custody.evm.max_block_range`, or the poll interval does not suit them. |
| `custody_head_stale` | Critical | An endpoint's newest block is old, so its head is not advancing. | The provider, or the chain itself, has stopped. |
| `custody_finality_stalled` | Critical | The `finalized` block has stopped advancing while the head moves. | The chain's finality has stalled, or every provider's view of it has. Withdrawals are slow, but nothing is lost. |
| `custody_connect_failed` | Critical | At start, the custody adapter could not connect. | Follow [Restart and recovery](restart-and-recovery.md). |
| `deposit_rejected`, `custody_deposit_rejected`, `house_deposit_rejected`, `deposit_unrepresentable`, `deposit_reversed` | Critical | A deposit was not credited, or the quorum proved that a credited deposit was reversed. | Read the `reason`. None of these can be fixed on the trading server. Call the owner. `deposit_reversed` debits the account once, except for a receipt that moved to its replacement in the same command, whose cash nets out. A reversed deposit that the chain includes again is credited again, less some write-offs, at most the deposit's principal. Those are the write-offs against the account since the reversal that no other returning deposit has repaid. The custody watcher may be moving a reorganisation's deposits one at a time when a protocol activation to V83 or later ([version list](../../crates/core/src/protocol/versions.rs)) applies. The activation can then raise one `custody_deposit_rejected` with reason `conflicting_receipt` for that move or credit. The watcher's next poll moves the deposits together. If the trading server's log then shows `reorganisation moved its receipts together` and no balance changed, nothing more is needed. The reason `invalid_receipt_event` on `custody_deposit_rejected` means that the receipt lacks its vault event, which the engine needs in order to count the deposit. The custody watcher then raises `custody_chain_inconsistent`, and retries the receipt at every poll. It credits no later deposit meanwhile. This is not expected. |

The `quorum` field of a custody quorum alert names the reader whose quorum was lost. The deposit
watcher's quorum, `quorum=custody`, feeds credits and checkpoints, so its loss is Critical and
pauses crediting. Every other reader feeds neither, so it raises its quorum alerts as Warnings, and
a lost quorum pauses only that reader. These are the readers that an operator meets most often:

- `quorum=operators` pauses only the operator list;
- `quorum=log_heads` pauses only the log-head read;
- `quorum=relayer_balance` pauses only the read of the checkpoint relayer's balance;
- `quorum=staking_terms` pauses only the check of `InitStaking` against the staking contract;
- `quorum=standby_keys`, `quorum=liveness` and `quorum=seed_relay` pause only the reads of standby
  keys, of the liveness rule and of the seed receiver.

A rotation-set member's other readers, such as `promotion`, `vouching`, `member_link` and
`liveness_caller`, behave in the same way.

### Quorum lost

Use this procedure when `custody_rpc_quorum_lost` fires, or when a provider disagrees with the
quorum.

1. Test each provider yourself, outside the trading server, from a machine other than its host:

   ```shell
   for url in <provider urls>; do
     echo "$url: chain $(cast chain-id --rpc-url $url)  head $(cast block-number --rpc-url $url)  finalized $(cast block finalized --rpc-url $url -f number)"
   done
   ```

   `<provider urls>` are the URLs in `custody.evm.providers`, separated by spaces. Every chain id is
   `42161`. The heads lie within a few blocks of each other, and the finalized blocks within about a
   batch. A provider that is far behind, on another chain, or returning errors is the fault.

2. Compare an answer that every provider should give alike, at a block that every provider has:

   ```shell
   cast call $VAULT 'totalDeposited()(uint256)' --block <finalized block> --rpc-url <provider url>
   ```

   `<finalized block>` is a finalized block number from step 1. Run the command once for each
   provider. Every provider prints the same number.

3. If the providers are healthy but the trading server cannot reach them, the cause is on the host's
   side, in its network or its outbound traffic rules.

4. Wait for the quorum to return. It returns by itself once enough providers answer identically, and
   the alert resolves.

5. If a provider must be replaced, plan a new release. Choose a provider run by a different operator
   from the others, because the quorum protects against one provider giving false answers only if
   the others are independent of it. Every provider must serve state back to
   `custody.evm.start_block`, which needs archive access.

A provider's key is a delivered secret, not part of the configuration. Rotating a key therefore
needs a delivery and a restart, but no release, as [Secrets](key-recovery.md#secrets) describes.

**How to tell it is resolved.** `custody_rpc_quorum_lost` resolves, and crediting resumes.

**When to escalate.** Call the owner if `custody_chain_inconsistent` fires, or if a provider keeps
disagreeing with the others.

### RPC budget

The deposit watcher polls every 15 s (`custody.evm.poll_interval`). This section counts what one
operator and two members send each provider, sharing one account per provider. It counts at the
launch heartbeat interval of 140 seconds, and says which plans carry the load. No free tier does
once a turn names the operator, as the last table shows.

Every read goes to all three providers, so each provider sees every logical read once. The counts
are JSON-RPC calls per provider, measured by this harness:

```shell
cargo test -p engine-node --lib rpc_budget -- --ignored --nocapture --test-threads=1
```

- **The deposit watcher.** The harness counts its calls over a fake chain at Arbitrum One's 4 blocks
  a second, with a finalized tag about 4,800 blocks behind the head.
- **The other readers.** It counts one read of each through the real quorum, while a turn of a set
  of three names the operator.
- **The counted provider's tip** is a block ahead of the others', as one provider's often is. Each
  read at a block that the quorum agrees on then reads that provider's header there too.
- **The seed relay and the operator list** are read from the code.

| Reader (interval) | Calls per provider per read | Per day, per provider |
| --- | --- | --- |
| Deposit watcher (15 s, `custody.evm.poll_interval`) | 26 | 149,760 |
| Liveness rule's chain read (35 s, a quarter of the heartbeat interval, operator in a turn) | 18 | 44,434 |
| Liveness rule's member list (70 s, the first chain read a minute after the last list, operator in a turn) | 10 | 12,343 |
| Log-head read-back (every 17.5 s while a turn names the operator) | 6 | 29,623 |
| Log-head turn read (before each post and at least every 30 s, twice every 70 s, in a turn) | 14 | 34,560 |
| Checkpoint relayer's balance read (5 minutes) | 6 | 1,728 |
| Operator's standby renewal (60 s, with `operator.rotation_enabled`) | 8 | 11,520 |
| Operator's log check (at most 15 minutes, one member asked) | 10 | 960 |
| Fallback fixer (30 s, `liveness.fallback_interval`, every trading server) | 14 | 40,320 |
| Liveness caller (35 s, a quarter of the heartbeat interval, member between turns) | 16 | 39,497 |
| Follow stint (16 s, member between turns) | 30 | 162,000 |
| Seed relay (60 s, every member) | 11 to 12 | 17,000 |
| Operator list (60 s, only with `registry.lens`) | about 14 to 24 | up to 35,000 |

While a turn names the operator, the watcher makes 26 calls a poll, however many blocks the poll
adds. They are 13 block headers, 10 `eth_call`, 2 `eth_getLogs` and one `eth_chainId`.

Five of the `eth_call` read how many events each mirrored contract has emitted by the staking
window's last block. The watcher checks that each count matches the events that it has mirrored.
Those contracts are the staking contract, the registry, the schedule, the parameter vote and the
fault proof. The harness configures all five, as the release configurations do.

Before the registry names a schedule, the watcher makes 28 calls a poll. Its two extra `eth_call`
read the schedule that the registry names. One finds the turn by which the registry would name the
operator. The other checks the schedule's governance record, which the watcher reads only once the
registry names the configured schedule.

The 13 headers are these:

- Six headers are the two finality tags, each read with the head and voted at a common height.
- Two headers are the deposit window's last block. The first is read with the window's deposits,
  for its hash. The second is read on its own, for its time, while the vault counts its deposits,
  as the release's vault does. That time bounds the age of any deposit that the scan has not read
  yet, and the checkpoint hold for the input counters uses it.
- The other five are the finalised frontier and the scanned boundary read again. They are also the
  staking frontier, the staking window's last block, and the staking range read's binding to it.

The watcher reads no header for each block. A block's hash commits to every block below it. The
boundary's header, read again each poll, therefore detects any reorganisation of the blocks that the
scan has read (`docs/security-model.md`).

- **A deposit** costs one more header when its block is scanned. Before its principal is released,
  it costs another header, and two `eth_call` that read the vault's record of it in the release
  tag's block.
- **A staking window that holds mirrored events** also reads the headers from its lowest event block
  up to its end, to link each event to the release tag's chain. It reads one more `eth_getLogs` for
  each event block, which reads that block again by its hash.

Other readers make these calls:

- **A member's follow stint** is a period in which it follows the operator between its turns. At the
  latest agreed block, it reads whether a promotion names its standby key, and whether the schedule
  still lists the key as promotable. It also reads the posted log head that it pins its copy to. It
  reads the vault's signer epoch, the vault's numbered period under one signing key pair, under
  which it holds the operator's ML-DSA key.
- **The operator's standby renewal** reads whether the schedule still lists its standby key.
- **A member's liveness caller** also reads once for each head that its stream brings while the
  chain's newest head is old enough to relay. That happens only while the operator's own posts fail,
  so the counts leave it out.
- **Before the caller records a head on chain** that its stream did not bring, it checks the head's
  ML-DSA signature. It reads the vault's key for the epoch, the head and its stored hash.
- **Each provider then finds the blocks** timestamped with the head's posting time, by a few dozen
  headers. It reads the head's log there, which carries the signature, with one `eth_getLogs`. The
  first provider whose log shows the signature answers.
- **The trading server checks a head the same way** before it freezes on it, or will not start
  below it. The stream brings the operator's heads before they land, so the counts leave these reads
  out too.

The liveness rule's member list also reads more for each attestation of a member's promotable
standby key whose quote verifies. It reads that candidate's registered release and the release's
approval, at the same block. For a member whose link did not answer, it reads them at the latest
agreed block, with the member's first answered status.

When an attestation's quote fails, the liveness rule checks that member's attestation again only
once the member serves another one, which it quotes once a turn. Once an attestation verifies, the
rule keeps the key's ML-DSA-65 half, and reads neither the release nor its approval again. The
counts therefore leave these reads out.

The operator's log check reads, for each member that it asks, the member's promotable standby key.
It reads the registry, its schedule and the key, at the vault's finalized block, once the providers
hold that block final.

The check runs at most once a checkpoint. A checkpoint waits for the last one's finality, about 15
minutes on Arbitrum One. The table therefore counts one read every 15 minutes, of the one member
that usually answers.

The fallback fixer reads every 30 s. Anyone may fix a turn's fallback block, including a draw, and
the schedule's governance may replace the seed receiver at any time. The block's hash must then be
recorded within 256 blocks, 64 s on Arbitrum One.

Once a block is fixed, the fixer reads every 5 s until the hash is recorded. After a slow poll, the
wait before its next read shrinks, down to none. A read and a send as slow as that poll then still
fit inside the 64 s.

Per provider account, a day's load is the current operator's readers plus the other two members'.

- **The operator's readers** are the watcher, the liveness rule, the log-head reads, the relayer
  balance read, the standby renewal, the log check, the fixer and the seed relay.
- **Each member's readers** are the liveness caller, the follow stints, the fixer and the seed
  relay.

While a turn names the operator, the harness counts 808,882 calls a day before the seed relays and
the operator list:

- 460,546 `eth_call`
- 264,761 `eth_getBlockByNumber`
- 71,767 `eth_chainId`
- 11,520 `eth_getLogs`
- 288 `eth_getBalance`

The three seed relays add about 51,000, so the account sees about 860,000 calls a day, about 10 a
second on average. The costs below count the seed relays' calls at the price of an `eth_call`.

The seed relays' fork watch adds one `eth_call` to each provider a poll. That is about 4,300 a day
for three trading servers, more while it reads a rejected fork. It is under 1% of the total, so the
figures below stand.

Before the registry names a schedule, no turn names the operator, and members run no caller.

- **The liveness rule** still reads every 15 s, with 10 calls a read that stop at the registry.
- **The log-head poster** reads the posted head, and whether a turn names the operator, every 30 s.
  It also reads every second from just before each turn's boundary, for 30 s and its trusted time
  sample's width. That is about 36 reads, of 6 and 7 calls.
- **The harness counts** 336,276 calls a day for three trading servers then, and about 387,000 with
  the seed relays.

| Provider | Published limit | The load against it | Result |
| --- | --- | --- | --- |
| Alchemy | Free: 30,000,000 compute units a month and 300 a second. Pay as you go: $0.525 per million compute units and 10,000 a second ([pricing plans](https://www.alchemy.com/docs/reference/pricing-plans)). `eth_getBlockByNumber` costs 20, `eth_call` 26, `eth_getLogs` 60 and `eth_chainId` 0 ([compute unit costs](https://www.alchemy.com/docs/reference/compute-unit-costs)) | About 19 million units a day, 579 million a month, and about 223 a second on average | The free tier does not fit. Pay as you go fits, at about $304 a month. |
| Infura | Free: 3,000,000 credits a day and 500 a second. Developer: 15,000,000 a day for $50 a month. Team: 75,000,000 a day for $225 a month ([pricing](https://docs.infura.io/get-started/pricing/), [plans](https://www.infura.io/pricing)). `eth_getBlockByNumber`, `eth_call` and `eth_getBalance` cost 80 credits, `eth_getLogs` 255 and `eth_chainId` 5 ([credit costs](https://docs.infura.io/get-started/pricing/credit-cost/)) | About 65 million credits a day | Team fits, at $225 a month, using 87% of its daily credits. The operator list's reads, when `registry.lens` is set, take it to about 91%. |
| dRPC | Free: 210,000,000 compute units per 30 days, with a dynamic limit of about 2,100 compute units a second ([free plan, 2025-05-13](https://blog.drpc.org/upcoming-changes-to-drpcs-free-plan-effective-june-1-2025/)). Pay as you go: 20 units a request, $6 per million requests ([flat pricing, 2025-05-29](https://blog.drpc.org/announcing-flat-pricing-simple-transparent-fair/)) | About 516 million units per 30 days, 26 million requests | The free tier does not fit. Pay as you go fits, at about $155 a month. |
| PublicNode | None published ([publicnode.com](https://www.publicnode.com/)) | | Cannot be budgeted. A free public endpoint can limit any client without notice, so it counts as a provider that may fail, never as one the quorum can rest on. |

Check each limit on the provider's page before relying on it, because they change.

**What fits.** The cheapest set that carries the load with room to spare costs about $380 a month.
It is dRPC on pay as you go and Infura's Team plan, with PublicNode as the third provider.

- **Infura's plan** leaves about 13% of its daily credits spare, or 9% with the operator list. A
  provider past its daily limit fails every read until the day resets.
- **Alchemy on pay as you go,** in Infura's place, costs about $459 a month with dRPC, and has no
  daily limit.
- **The quorum rests on the two paid providers,** and loses its majority whenever either of them
  fails. A second paid provider in the third seat costs more, and keeps a provider's failure from
  pausing crediting.

Before a schedule is named, the load fits Infura's Team plan. It also fits dRPC on pay as you go,
at about $70 a month, and Alchemy on pay as you go, at about $143 a month. It exceeds dRPC's free
tier by about 11%.

The timelock names the schedule in
[Deploy the rotation contracts](deploy-and-rollback.md#deploy-the-rotation-contracts), before
[First deployment](deploy-and-rollback.md#first-deployment) starts the first trading server. From
then on, the liveness rule and the callers read the chain four times a heartbeat interval.

Size the plans for the load once a turn names the operator. That load starts with a mirrored event,
not a configuration change.

**What would lower it further.**

- **The deposit watcher's 26 calls a poll** do not grow with the chain. `custody.evm.poll_interval`
  therefore trades 149,760 calls a day at 15 s against a deposit credited up to one interval after
  its block is two blocks deep.
- **The rule and the callers,** 123,428 calls a day between them, read four times a heartbeat
  interval, every 35 s at 140 s. That gives a caller four chances to witness each slot.
- **The follow stints carry the most,** 324,000 calls a day for two members. They read once a stint,
  so that a member notices its own promotion, and a new signer epoch, promptly.

**`max_block_range` and `stall_critical_after` at 15 s.** Both stay.

- At 15 s, the watcher reads about 60 new blocks a poll, far under `max_block_range = 1000`. After
  an outage, it reads 1,000 a poll, which is about 67 blocks a second against 4 produced. The
  staking mirror's range read stays within it too.
- A provider that rejects a range this large makes the watcher halve the range and grow it back
  (`custody/sizing.rs`). The value is therefore a ceiling.
- `stall_critical_after` is 1 hour, 240 polls. The longer interval therefore does not change when a
  stall pages.

The one exception to the poll interval is a carried log's staking re-mirror, which happens once,
after a move to a new vault ([vault-move.md](vault-move.md)). While the re-mirror is behind the
alpha's frontier, the watcher reads its next window at once.

A provider then sees the poll's calls, and a header and a by-hash read for each window that holds
events. They come back to back, at the pace that the providers answer, for the hours that runbook
estimates. The figures in this section are for the watcher once it has caught up.

## Checkpoint endpoint

Use this procedure when one of these alerts fires:

- `checkpoint_post_failed` or `checkpoint_relayer_low`;
- `log_head_post_failed`, `log_head_stalled` or `log_head_read_failed`;
- `checkpoint_endpoint_disagrees`;
- `checkpoint_strikes_unread`.

`[checkpoints].rpc_url` is an endpoint separate from the custody providers, and it carries the
relayer's transactions. It has no authority over funds. It must do these things:

- support `eth_sendTransaction`, `eth_getTransactionByHash` and `eth_getTransactionCount`;
- hold the funded relayer account;
- serve historical nonce reads.

The holder of the keys also reads several values through this endpoint. It reads the vault's
current release and the turn that admit a successor. It reads the rotation switch before it sends
delivered secrets.

A strict majority of the custody providers must read the same values at the same block before
anything moves. When they differ, `checkpoint_endpoint_disagrees` fires. The holder hands nothing
over, and a handover waits until they agree.

Compare the endpoint's answer with a custody provider's at the block that the alert names, for
example `cast call $VAULT 'currentRelease()(bytes32)' --block <block> --rpc-url <url>`. An endpoint
that answers wrongly is replaced in step 4.

The checkpoint worker also reads the vault's strikes through this endpoint at each retry. A read
that fails is tried again over half as many blocks, down to 100, and reads widen again as they
succeed. After 30 failed reads in a row, `checkpoint_strikes_unread` fires. Until a read succeeds, a
strike that retired this trading server's signing key goes unread, and the trading server keeps
accepting client requests.

If the endpoint is down, or the relayer cannot pay for gas, posts fail with `checkpoint_post_failed`
and the checkpoints queue. The queue is bounded, and a full queue raises `checkpoint_backlog`.
Trading continues, but no withdrawal is authorised until posting resumes.

With `[log_heads]`, the same endpoint also funds a second relayer, `log_heads.relayer`, which posts
only the log heads. It must differ from the checkpoint relayer, whose nonce tracking assumes that it
alone uses its account.

- **The ML-DSA-65 signature.** Each head carries the enclave's ML-DSA-65 signature, 3,309 bytes of
  calldata, which `LogHeads` also emits in the head's log. That costs about 103,000 gas more than a
  head without it: about 53,000 for the calldata and about 28,000 for the log.
- **On-chain verification.** A head that binds a turn or latches an assignment also has the
  signature verified on chain. That costs about 1.6 million gas more, one to three times a day.
- **The daily cost.** While a turn names the operator, the relayer posts about 1,234 heads a day.
  The signature therefore costs about 0.0025 ether a day at 0.02 gwei, more than heads without it
  would cost. About 0.0007 ether of that is for the logs.
- **Failures.** The second relayer's failures raise `log_head_read_failed` or `log_head_post_failed`
  as Warnings, and the poster retries. Checkpoints and trading are unaffected. While posts fail, the
  part of the log that could be cut back undetected is the whole unposted tail.

A rotating trading server, one with `operator.rotation_enabled`, must have `[log_heads]`. It raises
`log_head_stalled` after two posting intervals without an advance, not three. Its successor checks
the tail's head against the posted head at each handover, and a stalled anchor widens the tail that
the successor cannot check. While a turn names the operator, a posting interval is half a heartbeat
interval, so the alert fires after one heartbeat interval.

1. Check that the endpoint answers:

   ```shell
   cast block-number --rpc-url <checkpoint endpoint>
   ```

   `<checkpoint endpoint>` is `[checkpoints].rpc_url`. The command prints a recent block number.

2. Check the relayer's balance:

   ```shell
   cast balance <relayer> --rpc-url <checkpoint endpoint> --ether
   ```

   `<relayer>` is `checkpoints.relayer`, and the command prints its balance in ether. The relayer
   needs gas on Arbitrum One. With `[checkpoints.relayer_gas]` set, `checkpoint_relayer_low` warns
   below its `min_balance`, read at a block that the custody providers agree is final, and
   `engine_checkpoint_relayer_balance_eth` exports the balance. With `[log_heads]`, check
   `log_heads.relayer` in the same way, because no alert watches its balance.

3. Fund the relayer, or restore the endpoint. The queued checkpoints post in order once posting
   works.

   **Changes the live system.** Funding the relayer is a transfer, and the owner must approve it.

4. If the endpoint is gone for good, a new endpoint with a funded relayer is a configuration change
   and a new release.

   **While no checkpoint is accepted, two deadlines run: `staleAfter`, after which the vault rejects
   deposits, and `exitPeriod`, after which anyone can start the permanent exit. See
   [Deadlines that run while the trading server is down](reference.md#deadlines-that-run-while-the-trading-server-is-down).**

5. For a stuck fee, or foreign pending work at the relayer's nonce, follow
   [`checkpoint_backlog`](withdrawal-stalls.md#checkpoint_backlog). Before the next turn boundary,
   find why log-head posts fail, from `log_head_post_failed` and the second relayer's balance.

**How to tell it is resolved.** The alerts resolve, and the queued checkpoints post in order.

**When to escalate.** Tell the owner when the endpoint is gone for good, because the replacement is
a release and the deadlines above are running.

## Availability challenges

Use this procedure when `availability_challenged`, `availability_published_from_copy` or
`availability_unanswered` fires.

Anyone who cannot get part of the log a checkpoint commits to can challenge it on the `Availability`
contract. The challenge names one range of the checkpoint's instructions and holds the checkpoint
and every later one, so payments against them wait.

The trading server in office answers a challenge of its own checkpoint at once. It publishes the
range from a third relayer, `availability.relayer`, through the checkpoint endpoint, and that relayer
pays the gas. A range of 1 MiB takes about 12 transactions and 21 million gas, about $0.60 at
Arbitrum One's prices of December 2026.

Every other trading server that follows a copy of the log answers too: a rotation-set member between
its turns, and a standby, each from its own `availability.relayer`. So does `engine watch` with an
`[availability.responder]` key.

A copy waits until a third of the deadline has passed, 40 minutes at launch. The copy then publishes
the range only while the range is still unpublished, and stops once another publisher's range
stands. It raises `availability_published_from_copy` when it starts to publish, because the trading
server in office did not answer in time.

The bond pays only the publication that stands. A copy whose publication does not stand pays its own
gas, about $0.60 for a 1 MiB range and more for a larger one. Keep each member's, standby's and
watcher's relayer funded as you keep the trading server's.

The relayer must differ from the checkpoint and log-head relayers and from the liveness caller. No
alert watches its balance. Keep it funded for a few ranges at a hundred times today's gas price,
about 0.05 ether.

A lost challenge's bond pays the relayer for its gas, at a fixed rate per byte, through the bond
escrow. The escrow credits the relayer, and anyone can pay the credit out with
`BondEscrow.claim(<relayer>)`.

The deadline is 2 hours from the challenge at launch. `availability_unanswered` fires at half of it.
If the range is not published by then, anyone can strike the checkpoint. A strike retires the
signer, pauses payments and slashes the named member's self-bond, as
[A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes.

1. Find the challenge:

   ```shell
   cast call $AVAILABILITY 'challengeOf(uint256)((address,uint64,uint32,uint64,uint64,uint64,uint16,uint8,bool,uint64,uint64,uint64,uint256,bytes32,bytes32,bytes32))' <challenge> --rpc-url $RPC
   ```

   `<challenge>` is the alert's `challenge` field. The answer's eighth field is the status, `1`
   while open, and the fourth is the deadline in Unix seconds.

2. Check the relayer's balance:

   ```shell
   cast balance <relayer> --rpc-url <checkpoint endpoint> --ether
   ```

   `<relayer>` is `availability.relayer`. The command prints its balance in ether.

3. Fund the relayer, or restore the endpoint, as in [Checkpoint endpoint](#checkpoint-endpoint). The
   trading server reads where its publication stands on chain at each poll and goes on from there.

   **Changes the live system.** Funding the relayer is a transfer, and the owner must approve it.

4. If the trading server in office logs that the challenge names a checkpoint its log does not
   hold, it cannot answer it. A checkpoint that the vault holds and this log does not is not this
   trading server's history. Treat it as an incident, as [Incident response](incident-response.md)
   describes. A copy that trails the log logs the same line until it catches up, which is no
   incident.

5. If `availability_published_from_copy` fired, find out why the trading server in office did not
   answer. Its own `availability_challenged` and `availability_unanswered` alerts, or their absence,
   show whether it was down or could not publish.

**How to tell it is resolved.** The challenge's status is no longer `1`, and every alert resolves.

**When to escalate.** Tell the owner at once when `availability_unanswered` fires, because a strike
follows at the deadline.

## Price challenges

Use this procedure when `price_challenged` fires.

Anyone who finds a venue price in the log that the venue's own history does not support can
challenge it on the `PriceVote` contract. The challenge names one quote of a price instruction
under a checkpoint the vault holds. It holds that checkpoint and every later one, so payments
against them wait.

MONKEY stakers decide the challenge by a vote, not the trading server. Each voter commits to a
hidden answer for 12 hours, then reveals it for 12 hours, at launch. Once the reveal window ends,
anyone can resolve the vote, and each voter's `engine vote` does. The trading server raises the
alert from `[price_vote]` and sends nothing to the contract.

An upheld challenge strikes the checkpoint's signing key's epoch, as
[A checkpoint was struck](incident-response.md#a-checkpoint-was-struck) describes. The strike retires
the signing key and pauses payments. The next member is promoted. The named member loses its whole
self-bond. Half of it is held for the member's appeal, and the challenger takes the rest. A rejected
or inconclusive vote ends the hold.

1. Find the challenge:

   ```shell
   cast call $PRICE_VOTE 'challengeOf(uint256)((address,uint64,uint8,uint8,bool,uint64,uint64,uint64,uint16,uint64,uint64,uint64,bytes32,bytes32,address,address,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,(uint64,uint32,string,string,uint64,string)))' <challenge> --rpc-url $RPC
   ```

   `<challenge>` is the alert's `challenge` field. The answer's third field is the status: `1`
   while open, `2` once resolved and `3` once closed. The fourth is the outcome: `1` upheld, `2`
   rejected and `3` inconclusive. The twelfth is when the reveal window ends, in Unix seconds. The
   last is the quote: its sequence number, market, source, mid, time and futures contract.

2. Check the quote. A challenge claims that the trading server logged a price the venue did not
   publish. Compare the quote with the venue's published history for its market around its time, and
   look for a `venue_stale` or `market_no_price` alert from that time. Give what you find to the
   owner before the vote ends.

3. If the reveal window has ended and the challenge is still open, resolve it:

   ```shell
   cast send $PRICE_VOTE 'resolve(uint256)' <challenge> --rpc-url $RPC --account <account>
   ```

   `<account>` is any funded account. The call ends the vote by the revealed weight.

   **Changes the live system.** This is a transaction, and the owner must approve it.

4. If the outcome is upheld, `checkpoint_struck` fires. Follow
   [A checkpoint was struck](incident-response.md#a-checkpoint-was-struck).

**How to tell it is resolved.** The challenge's status is no longer `1`, and the alert resolves.

**When to escalate.** Tell the owner as soon as the alert fires, because an upheld vote strikes the
checkpoint and slashes the named member's self-bond.

## The access source

Use this procedure when `access_source_failed`, `access_deposit_retry_failed` or
`access_deposit_held` fires.

Eligibility declarations, orders, withdrawals and custody credits depend on a signed screening
answer from the access source, which `[access]` configures. When the source cannot be reached, or
its answer is stale, the affected action is rejected and nothing else changes:

- `access_source_failed` (Warning): the source rejected the request or failed, and the request stays
  unexecuted.
- `access_deposit_retry_failed` (Warning): pending deposits stay uncredited, because the retry
  cannot screen them.
- `access_deposit_held` (Critical): a screening decision holds a deposit, and only the source's
  later decision can release it.

1. Restore the source, or its credentials. The source's URL is in the configuration, so changing it
   is a new release. The source's signing authority is recorded in the log, and replacing it needs a
   fresh log.

**How to tell it is resolved.** The alerts resolve, and pending deposits are credited.

## How a price exists

Each market needs at least `min_sources` quotes. That is 2 for every launch market except the four
FX markets and the seven futures markets described below. The quotes must be no older than the
market's `max_age_ms`, which is 1 second. They must agree to within its `max_divergence_bps`.

Otherwise the market has no price. No order in it can be executed, including an order that closes a
position. Positions in it that fall below the close-out level wait until the market has a price
again.

There is one exception, for a market with a weekend margin. The production settings give no market
one. When such a market starts its weekend gap, the close-out executes at the market's last mark,
which is the last price before the market closed, however old that price is.

A market priced from two sources has no price when either source fails or goes quiet.

- **A source whose connection answers pings** keeps its quote counting for about 5 seconds plus
  `max_age_ms` after its last change.
- **A source that re-dates nothing** (TraderMade, CME, Coinbase Exchange) counts for `max_age_ms`.
- **The markets with two sources** are the crypto markets, and the share markets that two data
  vendors price.
- **The four FX markets** (10 to 13) and **the seven futures markets** (20 to 22, 25 and 30 to 32)
  take `min_sources = 1`. They price from Massive's forex or futures feed alone. They have no price
  while that connection is down, or quiet for longer than its quote counts.
