# Security model

This page states what each component of monkeytrading guarantees, and then its known limits. The
[security policy](../SECURITY.md) explains how to report a vulnerability, what is in scope, and when
a report counts as a new finding. A report that rests only on a limit stated here is not a new
finding.

- **Trading:** [signed requests and answers](#signed-requests-and-answers),
  [account screening](#account-screening),
  [trading rules and the operator's bounds](#trading-rules-and-the-operators-bounds),
  [price feeds](#price-feeds)
- **The log and custody:** [the published log](#the-published-log), [deposits](#deposits),
  [withdrawals and the exit](#withdrawals-and-the-exit),
  [the challenge window and the cap](#the-challenge-window-and-the-cap),
  [replay disputes](#replay-disputes),
  [the vault's governance](#the-vaults-governance),
  [MONKEY staking and distributions](#monkey-staking-and-distributions),
  [the move to a new vault](#the-move-to-a-new-vault)
- **The enclave:** [the enclave and its keys](#the-enclave-and-its-keys),
  [the enclave's clock](#the-enclaves-clock), [public certificates](#public-certificates),
  [post-quantum cryptography](#post-quantum-cryptography)
- **Operator rotation:** [elections and daily turns](#elections-and-daily-turns),
  [the seed relay](#the-seed-relay),
  [the log check before withdrawals](#the-log-check-before-withdrawals),
  [liveness and promotion](#liveness-and-promotion), [fault proofs](#fault-proofs),
  [challenge bonds](#challenge-bonds), [the log watcher](#the-log-watcher), [parameter votes](#parameter-votes)
- [Development settings](#development-settings)

The operator runs the trading server, and signs its administrative instructions with the operator's
key. A node, in commands, configuration keys and output, is a running trading server.

A log written under an earlier protocol version replays under that version's rules. Where a limit
applies only to such a log, it says so, and the
[version list](../crates/core/src/protocol/versions.rs) describes each version.

## Signed requests and answers

Every request that acts for an account, such as an order, a cancellation or a withdrawal, must carry
the account's EIP-712 signature, or the signature of a session key that the account registered. The
engine accepts no contract signatures. A contract wallet therefore trades through a key that it
funds with the vault's `depositFor`.

The enclave signs every API response that a client relies on with both of its attested keys, ECDSA
and ML-DSA-65, and a client accepts the response only when both signatures verify
([post-quantum cryptography](#post-quantum-cryptography)). The signatures cover the request, the
response, and a challenge that the client chose. A client that sends a fresh
challenge can therefore tell a forged, replayed or substituted response from a genuine one. The
enclave signs only while its clock is within the bound of its trusted time, which it takes from public
Roughtime servers. On a stream connection opened with `signed=1` and a challenge, the enclave numbers and
chains every frame, so the client can also tell when a frame was dropped, repeated or taken from
another connection. It signs each frame with ECDSA and the chain with ML-DSA-65 at chain points, and
a client holds a frame as confirmed only once a chain point covers it.

Known limits:

- Anyone between a client and the trading server can delay or drop traffic, and signatures cannot
  prevent it. The stream's signed heartbeats let a client detect it.
- A signature binds a response to the bytes of the request and challenge it answers, not to one
  delivery of them. Someone in between can send the trading server a copy of a request, or open a
  copy of a stream connection, and the trading server answers each copy. A refusal can therefore
  answer a second copy of a request whose first copy was executed.
- Before a client shows a refusal of an order, a cancellation, a withdrawal or any other request
  that changes state, it must confirm the refusal with a signed read of the account under a fresh
  challenge. The account's next nonce does not show whether the request was executed, because a
  request refused for its expiry also uses its nonce.
- A response to a request sent without a challenge can be replayed as the response to another such
  request.
- These responses are unsigned: a browser's preflight; a refusal by the origin check, the rate
  limiter or the body read; a refusal of a malformed `X-Engine-Challenge`; every response while
  the trading server's clock is not within the bound of trusted time; and every response while the operator's enclave is
  fenced before a possible [promotion](#liveness-and-promotion).
- While responses are unsigned, a signed stream connection closes, unless it carries
  [log heads](#the-published-log), in which case it sends the heads without frames.
- The attestation, its collateral, the public archive and the health check are unsigned, because
  they prove themselves or carry nothing to rely on.
- The time that a response carries is the trading server's clock, which signed Roughtime readings
  discipline ([The enclave's clock](#the-enclaves-clock)). It is signed only while it lies within
  `time.max_drift` of trusted time, which is 15 seconds in production, so it is accurate to that
  bound.
- A contract account cannot sign a request, so it cannot trade, withdraw or declare its eligibility.
  A deposit made for a contract account is therefore never credited. It stays pending, and the
  [exit](#withdrawals-and-the-exit) refunds it to its payer. A report of this alone is not a new
  finding.
- A log written before requests were signed replays its unsigned requests. A log written before
  account screening keeps the authorisation rules it recorded. In a log from before eligibility
  declarations, a balance credited to a contract account can be recovered only through the exit.

## Account screening

Before an account's first deposit is credited, or its first order is accepted, the account must sign
an eligibility declaration. Declarations, orders, closes, withdrawals and payout reissues each need a
fresh decision of the screening source that the log records, about the account and the client's
network address. The decision must be signed by the authority the log records, and it must name the
account. The engine accepts it only while its observation time is no older than the recorded
freshness bound, and no more than a second later, than the time the trading server stamps the
request. The trading server keeps one decision for each account and client, and attaches it to each
of that pair's requests while it is fresh. A client is its address, or for IPv6 its /64, as the API's
limits count it. It asks the source again before the decision runs
out for a pair that sent a request within the bound. A deposit's decision instead names the deposit
that it screens, and backs only that deposit. A deposit from a payer confirmed as sanctioned is held
uncredited, and the trading server publishes the evidence for the hold.

A request's decision proves that the recorded source classified the account, and a client address,
as the decision says, at an observation time within the bound before the request's stamp. Unless it
names the request, it does not prove that the source was asked about that request, so:

- A change in the source's classification, such as a new sanction or a client in a restricted
  region, reaches an account's requests only when the trading server next receives a decision for
  it. Until then, the earlier decision keeps backing the account's requests, for at most the bound
  after its observation time.
- The host, which can delay or drop the trading server's calls to the source, can hold back a newer
  decision for as long.
- A refused decision is reused in the same way, so an account stays refused until the trading
  server receives a newer decision, and the source is not asked again on each of its requests.

A log written before protocol `V85` binds each request's decision to that request, as the
[version list](../crates/core/src/protocol/versions.rs) describes.

Known limits:

- A deposit for an account that has not declared stays pending and uncredited until the account
  declares. Meanwhile the trading server re-screens it only for a confirmed sanction.
- When the source returns an unknown classification or fails, the deposit stays pending and
  uncredited, and the trading server retries it automatically. The retries are bounded in rate, not
  in number.
- A wallet can declare and manage its session keys before its first deposit. What a wallet with no
  funds can add to the public log and to the state is therefore bounded by the fresh-account rate
  budgets, not by the cost of a deposit.
- Each client address holds a share of the shared fresh-account budget that is smaller than the
  whole. A client with several addresses can still exhaust the shared budget, and new wallets are
  then refused until it refills. A wallet with a pending deposit declares outside those budgets,
  against a budget of its own.
- The API's screening slots are shared in the same way. They bound the calls to the source that
  the trading server makes, when a request finds no fresh decision and when it refreshes one. Each
  account and each client address holds at most its share, a production trading server has at least
  68 slots for each second of the source's timeout, and a reserve of them goes only to requests that
  the account's current state shows can reduce risk, such as closing a position it holds or
  withdrawing cash it has, one at a time for an account. Refreshes never take the reserve, nor the
  last slot outside it. A client can still hold every slot while the source is answering if it has
  enough addresses and credited accounts: at the production values and a source that takes its full
  2 seconds, 68 accounts behind 34 addresses, two of the accounts holding a position or withdrawable
  cash.
- The trading server keeps decisions for at most 50,000 pairs of an account and a client at once. Past that, a request from a new pair waits for the source each time, as no decision is kept
  for it.
- A hold for a confirmed sanction has no automatic release or refund.
- Jurisdiction screening uses the address of the connection's peer or, behind a configured
  pass-through proxy, the client address in the proxy's PROXY protocol header. The host's network
  supplies both addresses, so neither is bounded against a host that relays or translates client
  connections.
- The log carries no client address, so a replay cannot check which address a decision was made
  for. The trading server attaches a decision only to requests from the client that it asked the
  source about: the same address, or for IPv6 an address in the same /64. No check in the engine
  establishes that.
- The engine checks the source's signature, freshness and subject, but it trusts the source's
  classifications. Their correctness rests on the source's provenance, which no check in the code
  establishes.
- The local screening source fixture is synthetic. A trading server with real attestation refuses
  its published signer.

## Trading rules and the operator's bounds

The engine applies the trading rules as code, with the house, the engine's own account, taking the
other side of every trade. The operator's key can move a trading setting only within the bounds
below, which the engine enforces. While [parameter votes](#parameter-votes) govern, a vote takes the
place of a notice, within the same bounds, and a fast-path vote can tighten some settings at once.
Sequenced time, used below, is the time that the trading server stamps on each instruction it
processes. A notice can be used from its time until seven days after it, in sequenced time; a change
it names needs a new notice after that, so no notice stays armed for the operator to use at a moment
of its choosing. The bounds are:

- No spread band is below its asset class's floor.
- A listed market's spread and margin bands change only after seven days' notice. Each spread rate
  stays between its launch rate and twice that rate, and each margin rate stays at or above its
  launch rate.
- The spread charged on reducing or closing a position never exceeds the market's closing spread
  cap. A cap is installed or adopted only at or above what closing a position in the first band pays
  at the widest stress level allowed, under both the parameters in force and those the market
  launched with. After listing, a cap can only be lowered.
- The close-out level moves only after seven days' notice, and only within 50% either side of its
  launch value.
- The stress parameters and a listed market's financing markup change only after seven days' notice.
  The operator can hold a stress floor of at most level 1, which lapses after 72 hours. The
  toxicity score's tiers change only after seven days' notice, and stay within 50% either side of
  their launch values.
- The pre-open windows, the one after a rollback and the one ending at each opening of a market's
  session, change only after seven days' notice, and each runs for no more than a day.
- A signed benchmark rate moves from the rate already applied by at most 300 basis points for each
  calendar day between their dates, and a market that holds positions stays on its benchmark.
- Once the log records the id of the operator's ML-DSA-65 key (FIPS 204), which is the keccak-256
  hash of its 1,952-byte public key, the operator's key is a pair. Every administrative instruction
  must then carry two signatures: the ECDSA signature of the operator's secp256k1 key over the
  instruction's EIP-712 digest, and an ML-DSA-65 signature over the text `engine.hybrid.v1`
  followed by that digest. The engine checks the ECDSA signature first, then the ML-DSA-65
  signature under the key whose id the log records, never under a key that the instruction alone
  names. It refuses as an invalid signature an instruction with the ECDSA signature alone, with
  another key's ML-DSA-65 signature, or with an ML-DSA-65 signature while the log records no id.
  The trading server refuses the same instructions before the log. A secrets bundle needs both
  signatures in the same way, and so does an admission that the log's own operator signs for a
  successor, as at an upgrade while rotation is off. An admission by a registry operator's or a
  turn's admin key needs both signatures too, its ML-DSA-65 half under the key id that the registry
  records for that admin key, read where the holder reads the address: the named operator's pair, or
  the turn's member's candidacy. A holder asks a successor for an admission's ML-DSA-65 signature
  when its configuration names the operator's ML-DSA-65 key or an operator registry. While no configuration names one and `engine admin` signs from a key file alone,
  the challenge, the admissions, the secrets bundles and the instructions read as the release
  before reads them.
- A trading server records the id from its configuration's `operator.pq_public_key` in the batch
  that activates V108, and V108 does not activate before the id is recorded. The engine records the
  id only beside the address it names, and only while that is the operator in effect with no
  rotation pending, so the two halves never belong to different keys. The trading server first
  applies, with a command of its own at the same time, any handover that has come due, which may move
  the key or leave a rotation pending, and records the id from the state that leaves; it never
  records the id while the log runs daily turns. Where votes govern the activation and no daily
  turns run, it records the id right before the vote's activation applies. A configuration that
  names no ML-DSA-65 key activates no version after V107. The trading server refuses to start on a log that records another
  id for the configuration's address, on a log past V107 under a configuration that names no
  ML-DSA-65 key, and, under a configuration that names one, on a log that runs daily turns and
  records no id.
- A client request that carries an ML-DSA-65 signature is refused as an invalid signature, and uses
  no nonce, because no account key has an ML-DSA-65 half.
- A new operator key takes effect seven days after its rotation is logged, and the old key then
  signs nothing. Once the log records the operator's ML-DSA-65 key id, a rotation names a pair, an
  address and a nonzero ML-DSA-65 key id, other than the pair in effect, so a rotation can keep the
  address and replace only the ML-DSA-65 key. Before the log records the id, the admin route and
  `engine admin` keep a signed rotation that names an ML-DSA-65 key id out of the log, where the
  release before would read it without the id. A passed vote mirrored from the chain cannot be
  refused, so a vote that carries such a rotation enters the log and the engine refuses it, while the
  release before reads that entry otherwise, as it reads any command a later release adds. A
  two-thirds vote of the rotation set for a command that both releases refuse is the limit of that. No handover then clears the id. From V108, an
  election, an installation or a daily turn that names another address alone is refused when it
  comes due, with the event `election_refused`, `installation_refused` or `turn_refused`, each of
  several that come due at once with its own event, in order. From V111 the registry names every
  admin key as a pair, which an election, an installation or a turn hands over, so only a handover
  the log mirrored before V111 names an address alone. The pair in
  effect stays, and so do the seated candidate and its time in office. A refused installation still
  ends the drawn turns and unseats the elected candidate, as the registry does on chain, and the
  operator's share then follows the operator's address until an election seats a candidate. No
  signed rotation that names an address alone can be pending then, because the id is not recorded
  while a rotation is pending.
- No holding time pays a lower profit fee than at launch. The base fee moves only between its launch
  value and one and a half times that value. The fee curve moves only to one that is at or above the
  launch curve at every holding time, and that reaches its base rate within 30 minutes at most. Each
  change takes effect after seven days' notice.
- When you add to a position, its opening time becomes a size-weighted average, in which the part
  already held counts as no older than the last holding time of the curve the log launched with.
  This holds whatever curve is in force.
- The volume tier table changes only after seven days' notice, and it keeps its launch tiers. No
  volume threshold or day divisor falls below its launch value, and no best-price share rises above
  its launch value. At every tier and position size, each market's spread stays between that tier's
  launch spread and twice it, as does the spread of every tier below one whose threshold or day
  divisor was raised.
- Each tier's margin floor stays at or above its launch value, and a higher tier's floor is never
  above a lower tier's. The initial requirement, which new positions and withdrawals must meet,
  charges every margin band at least the account's tier floor. Close-outs read only the market's own
  bands. A trade or withdrawal admitted below that requirement, or a close-out caused by a tier or a
  floor, is in scope.
- Each tier's limit on working orders, and its request rate, is set for every tier or for none.
  Where the launch values set them, as the production values do, each stays at or below its launch
  value, and neither falls as the tier rises. A new working order beyond the account's tier limit is
  refused, while orders already working stay. The trading server admits a credited account's signed
  requests at its tier's rate. A limit raised above launch's, or an order placed beyond a tier's
  limit, is in scope.
- Each tier's fee discount, financing discount and emissions boost stays at or below its launch
  value, and none falls as the tier rises. No notice or vote can therefore make a higher tier pay
  more fee than a lower one, or raise a benefit above its launch value. A fee or financing charge
  below what the tier's launch discount allows is in scope.
- The daily rollover time moves only after seven days' notice. A new rollover time keeps the
  rollover already due. Each rollover charges one day's financing for each day of sequenced time
  since the previous rollover, and financing charged faster than this is in scope.
- A listed market's price rules change only after seven days' notice, tighter as well as looser and
  whether or not the market is reduce-only, and are never loosened beyond the market's launch rules.
  Rules under which a market that holds positions would have no price are refused, reduce-only or
  not, noticed or voted. A change outside a vote with no notice, or price rules loosened beyond these
  bounds, is in scope.
- A futures market's contracts, from the one it prices from on, change only after seven days' notice,
  though a contract can be added after the last at once to a market that holds no positions. A
  contract renamed, dropped or moved, or added to a market that holds positions, outside a vote with
  no notice is in scope. A market with no gap recorded to its next contract rolls onto it
  once its front contract has had no price for seven days, at the first command past the next
  contract's roll time at which the next contract has a price, from the market's last mark, so the move
  between the last mark and that price is never booked. The seven days count sequenced time, the
  market's closed hours included, only while a next contract is listed, and start again whenever the
  next contract changes. A front that stops being quoted before a gap is measured therefore leaves the
  market without a price for at least seven days, and longer when the next contract is listed after
  the front stops. While the front's venues quote it, a roll from the mark takes seven days in which
  the front has had no price, closed hours included: an outage of those venues together with the
  closed hours before, within and after it. A market rolled from its mark sooner is in scope.
- A calendar change by the operator cannot close a listed market within seven days at any time its
  calendar in force has it open, whatever the market's weekend margin and whether or not it holds
  positions. The bound does not hold back a change that only adds trading hours, or one that closes
  the market only from seven days after it is logged, though the weekend closure bound below and a
  pending dividend or split still apply. A market's first listing may name any calendar. A vote's
  calendar change waits the vote's seven days, and then may close the market at once. A calendar
  change outside a vote that closes a listed market within seven days is in scope.
- A market's minimum distance for take profit and stop loss levels moves only after seven days'
  notice, and only between its launch value and twice that value.
- A market's guaranteed-stop values move only after seven days' notice, or by a vote. The premium, the
  minimum and maximum distance, the multiples of the minimum distance at stress levels 1 and 2, the premium
  slope and the gap budget stay between their launch values and twice those values, and the
  cap on the market's share of the worst-case loss never rises above its launch value. The house caps the
  shortfall on the guaranteed stops it holds at each market's gap budget, in each market and in total, below
  the headroom that stress level 1's utilisation trigger leaves, and it refuses a stop or an added fill that
  would pass a cap. A gap past the budget costs the house more than the cap.
- A knock-out market is held at listing to its underlying's schedule, price rules, quote currency, financing,
  contracts, spread bands, minimum level distance and guaranteed-stop values, and its terms never change after
  listing. Its position is the underlying's, long for a bull and short for a bear, with the trader's level as its
  guaranteed stop, so the same fill, cap and exit paths apply. Its close-spread ceiling is its own and is adopted beside its underlying's (the operator runbook says so). The most a position can lose and its premium are held back from free
  margin and leave the account's cash only when the level fires, so the exit pays an open position whole. A price command for an underlying stores its quotes for its knock-out markets in the same command, so an account holding both never sees one repriced while the other is stale and the two indexes cannot part; a price command naming a knock-out market is refused, and no feed names one. An underlying's reduce-only switch, stress floors and caps govern its knock-out markets too: they take its stress level, count in its house exposure and cap, and share its guaranteed-stop cap. An underlying's terms move only together with its knock-out markets', by a notice for the underlying that is recorded for them and a relisting that moves them all or none. A split or dividend on the underlying is scheduled on its
  knock-out markets too; one scheduled on the underlying alone leaves their positions and levels unscaled.
- A dividend or split stays within the corporate bounds in the parameters. Those bounds move only
  after seven days' notice, and never beyond their launch values. While votes govern, only a vote
  can schedule a dividend or split. At launch, the bounds are:
  - the cash dividends that a market pays with less than seven days' notice total at most 10% of the
    share's reference price within any seven days, measured in the units held at their capture;
  - a split is at most 20 to 1 in either direction, needs seven days' notice, and applies only after
    the capture of every pending dividend;
  - at least two of the market's trading sessions close, on distinct dates, between the action's
    scheduling and its previous close. That previous close falls at least one day after scheduling
    for each trading day beyond the first.

  A dividend scheduled by a vote is not held to the 10% limit, and a split scheduled by a vote does
  not need seven days' notice. The ratio limit, the trading-day rule and the order after pending
  dividends still apply to both. A corporate action already pending when these bounds first applied
  to a log keeps the rules it was scheduled under. A corporate action applied outside these bounds
  is in scope.
- The production settings give no market a weekend margin, so margins do not change with the time
  of day or week. A weekend margin is a higher margin over a market's weekend closures, which are
  closures of at least 40 hours. One can be added to a listed market, or changed, only after seven
  days' notice.
- For a market with a weekend margin, a calendar change by the operator also cannot narrow or remove
  a weekend closure that starts within seven days.
- A weekend margin applies to new positions and withdrawals from two hours before a weekend closure
  until the market reopens. An account below it when the closure starts is closed out in that market
  at the market's last price. A weekend margin change beyond these bounds, or a position held across
  a closure below its weekend margin, is in scope.
- The house loss is the house's net asset value less the net capital moved into it. Once the house
  has lost money to its clients over the trailing day, every market rises to the stress level that
  the house loss trigger sets. The stress levels keep that trigger at its launch level or above,
  with a threshold no higher than its launch value. A trade or close-out executed below that level
  while the house is behind on the day is in scope, and so is a change beyond this bound.
- While the parameters name offset groups, close-outs read each account's portfolio requirement: its
  per-position requirement at the market's bands, less each group's credit on the exposure its
  positions on one side match on the other. That requirement is never above the per-position one,
  and never below each group's floor share of its matched part's. A close-out closes, one step at a
  time, the position or group whose closing restores the account with the least value closed, a
  group's positions together while all of them can trade. Each step is judged at the stress level and
  volume tier its own trades pay: a group's later positions at the house's net asset value, valued at
  the marks, and at the volume tier, each as the group's earlier trades leave it. Every account that a
  trade, a triggered order or a level fills is checked for close-out once the instruction's trades are
  done. The groups, their members, loadings and bounds are fixed at launch. Each residual shock and
  floor share moves only up, within its bound, after seven days' notice or by a vote, and a fast-path
  vote may raise a floor share. The grid's shocks are the same at every time. A market given a weekend margin raises
  only its own bands over its weekend closures, and each group keeps its credit: an account below that
  whole requirement when such a closure starts is closed out in the closing markets at their last
  prices. A market without a weekend margin has no weekend close-out. New risk and withdrawals read
  the same requirement at initial bands, each band at least the account's tier floor and a group
  credited nothing while a member the account holds cannot trade; an order that only reduces is held
  to it when it would raise the requirement judged with every group's credit kept, a shut member's
  included, while a close-all, a triggered order, a level and a close-out never are. An account left open below its close-out level after an instruction, a close-out of an account
  above it, a fill or withdrawal that leaves equity below the initial requirement it is held to, or a
  requirement or grid beyond these bounds, is in scope.

Known limits:

- An operator that loses either half of its pair, with no copy, can sign no administrative
  instruction, benchmark snapshot or secrets bundle. The engine refuses `rotate-operator` while
  operator rotation is on, or while daily turns name the operator, and a rotation needs both halves
  of the pair in effect. From V111 the next election or turn to another candidate hands the log's key
  to that candidate's pair, and while rotation is off the timelock's installation names a new pair,
  which signs seven days after its mirror is logged; the log has no working admin key until then.
  Before V111 elections, installations and turns name an admin key by its address alone, so none of
  them moves the key on a log that records the operator's ML-DSA-65 key id.
- The house loss trigger caps how fast the house loses, not what a fast client takes from the
  house's income. [The loss-rate trigger study](../research/loss-rate-trigger/README.md) gives the
  bound and the kinds of trading it leaves open.
- The profit fee follows each position's own holding time, and nothing links one account to another.
  Opposite positions held in two accounts can each age past the fee curve's last holding time. A
  client who then closes one leg as the price moves, and the other moments later, pays the base fee
  on a gain the curve would otherwise have taken. Offsetting positions in correlated markets within
  one account do the same, at some basis risk. The toxicity score's spreads and the house loss
  trigger bound what such trading takes.
- Margins stay the same across a market's closures, and no market carries a weekend margin. The
  house therefore bears any loss beyond an account's equity when a market reopens at a different
  price. The exposure caps bound the house's net position in each market, but not that loss.
- A pair of opposite positions in two accounts leaves the house's net position unchanged, so no cap
  limits it. Across a reopening, one account keeps its gain while the house bears the other's loss
  beyond its equity. Every tier trades at a market's own leverage, at which pairs held across every
  weekend pay on average on WTI, Japan 225, silver and US Tech 100, and the take grows with the margin posted, as
  [the launch-caps study](../research/launch-caps/README.md#paired-positions-across-session-gaps)
  measures for each market. A single gap wider than a position's margin and spreads pays a pair at
  any tier.
- A host that delays or drops a market's quotes lowers that market's markout spread, the unit of the
  toxicity score, which inflates every account's score in the market. The markout floor that each
  listing names bounds this, and the floor cannot change once the market is listed. Each launch
  floor is the market's markout spread over a year.
- A position opened and closed at the same reference price within the five-second horizon adds
  nothing to the toxicity score on either trade, while one held across a price move counts on both.
  Diluting a score therefore takes trades that bear the price's moves over the horizon.
- Such a position also counts nothing towards a volume tier, and volume counts only once a new
  position has been held for 60 seconds of sequenced time. A host that delays a client's order to
  open a position delays when its volume counts, and one that holds back a closing order holds back
  that count. Neither grants volume that was not traded.
- A host trading through its own accounts earns a tier only by holding the volume and paying both
  spreads on it, and the profit fee on any gain.
- An option series' mark is derived from its underlying's price, the time and the volatility surface the
  operator sets for its expiry. The operator's signature alone moves the surface, whether or not votes
  govern, inside the bounds the parameters name, which change only by a notice of seven days or a vote: a level range, a skew and a curvature
  range, and a speed, the whole step across one surface lifetime, so no run of commands outpaces it. A
  surface older than its lifetime stops repricing the series. Nothing trades a series yet, so these marks
  value no position; once one does, the exit pays at them, and the operator's surface is the oracle.

## Price feeds

Only a venue reached over TLS that ends inside the enclave can set or move a price. Every venue
endpoint is a `wss://` address on the venue's own domain, and its certificate is checked against
root certificates compiled into the binary. The host can therefore delay or drop a venue's quotes,
but it cannot alter them.

A production build refuses a configuration in which fewer venues quote a launch market, or any
futures contract that its listing names, than the market's `min_sources`. Every production market
but the seven CME-traded futures markets and the four foreign exchange markets needs fresh quotes
from two venues, so a delay beyond the bounds below on either venue leaves the market without a
price. The futures markets (US500, US100, US30, JP225, XAU-USD, XAG-USD and WTI) take
`min_sources = 1` and price from Massive's futures feed alone, because Massive's futures data
derives from CME's. EUR-USD, GBP-USD, USD-JPY and AUD-USD take `min_sources = 1` and price from
Massive's forex feed alone. These eleven have no price while Massive is unavailable, and no second
source checks a Massive print, so a bad print within `max_age_ms` sets their price. Two connections
to one venue, such as Coinbase's Advanced Trade and Exchange feeds or Kraken's two connections,
carry one source name. The engine holds one quote per source, the
later-stamped, so a venue read twice still counts once, and either connection keeps the venue's part
of the price while the other fails.

The host carries every byte to and from the enclave, including the Roughtime replies that set the
trading server's clock. A host could hold back a venue's stream and delay those replies to move the
clock back to match, so that the venue's timestamps would still look fresh. The drift bound on the
clock alone would then let prices run up to `time.max_drift` plus `max_age_ms` behind the market.
The age of a price is therefore bounded on the enclave's monotonic clock instead:

- Each venue connection sends a ping every `feeds.venues.ping_interval`. A TLS stream is ordered, so
  the venue's reply to a ping arrives only after every frame the venue sent before it. Any frame
  read after that reply was therefore sent after the ping.
- A quote is processed only within `feeds.venues.max_delay` of the newest ping that had been
  answered when the quote was read. This holds whether the host held the quote back on the network,
  or held back the trading server by stalling its disk or its processor.
- Sequenced time keeps pace with monotonic time whatever the trading server's clock does, falling
  behind by at most 10 milliseconds per second. After a restart, the trading server stamps nothing
  and drops venue quotes until that pace, counted from the last stamp, has passed every quote
  carried across the restart. For a market whose `max_age_ms` is longer than `time.max_drift`, this
  holds only as far as trusted time admits. A quote therefore counts for at most about its market's
  `max_age_ms` once it reaches the engine.
- A stall after an instruction is stamped delays that instruction, but not the stamp of any
  instruction after it.
- A rotation-set member opens its keyless venue connections a minute before its own turn, and holds
  their quotes back until its sequencer runs. A quote kept that way is held at its stamp to the same
  `max_delay` and `max_age_ms` as any other, so it gains no time. A connection that carries a key
  opens when the turn starts, since a vendor allows one live connection per account and the members
  share it, so those markets have no price for a few seconds at each handover.

A quote that sets the price at which an order is executed was therefore sent by its venue at most
about `max_delay` plus `max_age_ms` earlier. Under the production values of 2 seconds and 1 second,
that is 3 seconds, whatever the host clock reads and however the host delays the network. A book
that a venue has stopped updating can be priced for longer, as the limits below describe.

Known limits:

- Certificate validity is judged by the guest's wall clock, which the trading server keeps on trusted
  time inside the enclave, and revocation is not checked. A host holding a venue's private key that
  has been revoked could therefore pose as that venue, as could one holding an expired key before the
  first trusted time sample of a start.
- A locked book, whose bid equals its ask, is priced at that price from a feed of consolidated
  quotes and refused from any other. Alpaca's SIP feed and Massive's stocks feed carry the national
  best bid and offer across US exchanges, where the best bid on one exchange equals the best ask on
  another many times a minute in a liquid share, so the mid of a locked book is a real price. On
  those feeds a faulty stream that shows equal sides is therefore priced, not refused, and only the
  market's divergence check against its other sources bounds it. Every other feed is one venue's
  book (Coinbase, Kraken, Bitstamp, CME, Massive's futures), a blend of providers rather than an
  NBBO (Massive's forex), or both; equal sides there mean a broken stream, which a
  Coinbase or Kraken connection, keeping its book from earlier messages, resyncs on. A crossed book,
  whose bid is above its ask, is refused on every feed. Which feeds are consolidated is fixed by the
  venue and, for Massive and Alpaca, by the path of the endpoint the attested config names.
- A market listed after launch is not held to its `min_sources` by the build. Only the
  `market_unfed`, `market_no_price` and `futures_roll_overdue` alerts watch it.
- A venue sends a book, or a vendor a quote, only when it changes. On a Coinbase, Kraken, Bitstamp,
  Massive or Alpaca connection, a ping reply with no change to a symbol's quote since a read before
  the ping went out processes that quote's mid price again, which re-dates it. The re-dated book
  is stamped no later than the venue's clock, or the trading server's, when the ping went out, and
  is held to that ping's deadline. It therefore keeps the same bound, and a host that delays the
  reply only ages it. A Massive or Alpaca quote with a side that quotes nothing ends the
  re-dating of that symbol's earlier quote until a two-sided one arrives.
- Pings re-date a book for at most 5 seconds after the newest ping that had been answered when the
  book was read. A venue whose book stream stalls while its connection still answers pings can
  therefore hold its part of the reference price for 5 seconds plus `max_delay` plus `max_age_ms`
  after it sent the stalled book. Under the production values that is 8 seconds, or about 6 seconds
  when nothing delays the stream.
- Meanwhile the market keeps a price only while its venues' quotes lie within `max_divergence_bps`
  of their median, counted in whole basis points. For BTC-USD, ETH-USD and SOL-USD, each priced by
  two venues with a 25 bps limit, a stalled venue moves the reference price at most about 13 bps
  from the venue still quoting. That is half the limit, plus the rounding to whole basis points.
  Beyond it, the market has no price.
- Re-dating rests on a venue writing a ping reply behind everything it sent before reading the
  ping. Coinbase, Kraken and Bitstamp were measured to do so. Massive's and Alpaca's documentation
  says nothing of pings, heartbeats or how often a quote is sent. Their connections show they are
  alive by answering the WebSocket ping that every endpoint must answer (RFC 6455), and a
  connection whose ping goes unanswered for `feeds.venues.timeout` is dropped. That they write the
  reply behind what they sent is assumed, not measured, and Alpaca's documented slow-client error
  (407) shows it keeps an outgoing queue per client, where a reply written ahead of a queued quote
  would overtake it. A vendor that did so would have its previous quote re-dated for at most 5
  seconds, and a newer quote read from behind the re-dated one keeps its own earlier stamp, so the
  engine would hold the re-dated quote until it aged out. Massive's futures and forex feeds price eleven
  markets with no second source, so no divergence check would catch it. Measuring Massive's and
  Alpaca's ping replies against their quotes on a live connection under load is open. The TraderMade, CME and Coinbase Exchange connections
  re-date nothing.
- A re-dated vendor quote is never carried across its market's closure: a quote read before the
  market's hours end is not re-dated into the closure or past it. A dropped connection holds no
  quote, and one whose stream is past `max_delay` re-dates nothing. A vendor quiet for longer
  than 5 seconds plus `max_age_ms` leaves its market without a price until it sends again.
- The ping bound holds against the host, which cannot make a ping reply overtake what the venue sent
  before it. It does not hold against a venue that lags upstream of its own send queue. Coinbase has
  served one product's book from a source minutes behind its own, while answering pings at once and
  keeping the connection's other products current.
- Prices stay safe in that case because each quote carries the venue's own time. The engine counts
  no quote older than `max_age_ms`, and re-dating moves a book's stamp on only by the time since the
  book was read, so the market loses that venue rather than taking its old price. A book sent after
  a re-dated one takes the re-dated book's stamp only when its own stamp would still count.
- Books that arrive already older than they count for, measured from when the venue sent them, for 2
  seconds raise `venue_stale` and resubscribe the product. The product is resubscribed alone on its
  connection where the venue allows that, and on a new connection if it stays stale, again after
  each further 2 seconds of such books, with backoff.
- Every part of this bound rests on the rate of the monotonic clock, as
  [the enclave's clock](#the-enclaves-clock) describes.
- A futures market's chart history from before its log begins is seeded from a provider's bars. The bars are
  shifted by the price gap between the old and the new contract at each later roll, measured on the provider's
  minute closes. For a roll that the log records, the trading server measured that gap on its own quotes instead.
  Once the log has recorded a roll, seeded history can therefore sit above or below the log's prices by the
  difference between the two measurements. Seeded history is marked `seeded_from_provider`, a mark from the log
  replaces it, and nothing the engine trades on reads it.

## The published log

The trading server sequences instructions, which means that it orders them, stamps them and applies
them to the engine. It publishes every instruction, together with the events that the instruction
produced. At regular intervals, called checkpoints, the enclave signs a root over the entire state
and posts it to the vault. A root signed before its log activates protocol `V91` leaves out part
of each receipt-backed pending or held deposit's record: the reference the record names inside it,
and a held one's screened payer and the reason it is held. The signature over a daily snapshot's
whole encoding binds them (below). Anyone can replay the log with this repository's code, and check
the signed root at each checkpoint. Replies, stream entries and signed withdrawals leave the trading
server only once the batch that holds them is durable on disk.

A checkpoint also signs what the log's commands add up to. The trading server hashes each command, from
its canonical JSON, into a cumulative command prefix, and each checkpoint signs the prefix after its last
command, so a later dispute can name commands against a checkpoint. A command whose seal is in the
`engine.command-origin.seal.v2` format hashes in chunks: the digest of the first 65,536 bytes under the
domain `engine.log.command.v2`, then each further 65,536-byte chunk hashed onto the digest before it with
SHA-256. A contract can therefore rehash a command larger than a transaction one chunk at a time with the
SHA-256 precompile. Commands with an earlier seal keep the one-shot digest under `engine.log.command.v1`.
A checkpoint also signs a root over prefix points: the prefix after the last command, and after the
earlier of every 1,000 commands or 1 MiB of entries since the last point, with every checkpoint entry a
point. A checkpoint's points start at its parent's and end at its own, so a dispute can name a stretch
of the log between two signed prefixes without the commands before it.

From protocol `V114` every leaf of the state is bounded, so a dispute's step carries a bounded amount of state. Each
collection and string that a listing, the parameters, a vote or a command carries has a cap, about four times the
largest launch value, with room where launch uses none. The engine refuses an instruction past a cap with a reason
that names the cap and repeats none of what it carried: a listing, notice or vote as the administrative instruction
it is, a price as a refused price, and any other instruction as `input_refused`. The binary parameters name only
listed markets, binary state is kept for at most 16 underlyings at once, and an underlying's volatility level,
weekly step and listing horizon go once neither the parameters nor a listed series names it. At most 64 short-notice
dividends go ex from seven days ago on, and the benchmark history keeps at most 16,384 dated observations. A
restriction or relisting that would merge a market's margin bands past 16 is refused, and a quote past its freshness
window gives its source's place up to a new one. The trading server refuses to sequence an instruction whose
canonical JSON takes more than 16 MiB, and from `V114` a replay refuses a log entry that does: the tools that build
instructions refuse one first. The waiting elections, the rotation sets, the turn assignments and refused turns,
each penalised member's fault record, the time in office, the frozen binary models and launch terms, each market's
pending listing notice, launch bands and proposed listing, each pending governance change and each of an account's
reversed deposits have leaves of their own, so the remaining-state leaf and an account's reversed-deposit leaf stay
bounded however many the mirrors and listings record. The engine's bounds test walks the shape of every leaf's state
and every instruction, fails on a collection or string with no stated bound, and prints the worst-case size of the
remaining-state leaf and of one market's leaves. Each holder that a corporate action captures has a leaf of its
own. The action's leaf keeps the instruction, the number of holders captured and the reason a failed split failed.
State a version before `V114` wrote within its own rules stays as it was. A dispute step reads the remaining-state leaf
and every market's leaves; at every cap at once that is about 34 MB once a market's trail peaks leave its leaf,
which the dispute's step budget has yet to be measured against.

With `[checkpoints]` configured, the trading server verifies its replayed log at startup against the
latest commitment posted to the vault, at custody finality. It refuses a shorter or conflicting log
before it serves anything or opens its history for writing. Checkpoint signatures are verified
against their chain, their vault and their named signer. Each new checkpoint also signs the exact
sequence number and root of its predecessor, which the vault compares atomically, so two publishers
with one key cannot both extend the vault's chain.

The trading server posts each checkpoint to the vault's checkpoint store, which keeps every field the
enclave signs for each sequence number, with the signer and the block time of the post. The store
refuses a checkpoint whose epoch is not the vault's current signer epoch, whose stamp is earlier than
its parent's, or whose stamp lies more than its tolerance from the block's time either way: 15 minutes
at launch, set when the vault is deployed and bounded between a minute and 30 days.

The enclave seals each instruction: it signs a chained digest of the instruction, its stamp and its
events, chained to the digest before it back to the last checkpoint, whose sequence number and root
start the chain. A seal in the `engine.command-origin.seal.v2` format also signs the instruction's
sequence number and the vault's signer epoch, so a seal names the epoch it was made under.
`engine replay` computes every instruction's chained digest, and checks that every seal is well
formed: a 65-byte signature with an Ethereum recovery id, both scalars in range and a low `s`, a
signer that is not zero, the log's deployment once the replay knows it, and logged events. It checks
a seal's signature in full only at the first and last instruction of each run. A run is the longest
stretch of consecutive instructions in one checkpoint interval whose seals name the same signer,
deployment and epoch, in the same format. A run ends at a checkpoint, at a seal that names another
signer, deployment or epoch or is of the other format, at an instruction with no seal, and at the
end of the log, so a run never spans a change of the signer its seals name. The run's last seal
signs a digest that chains every instruction, stamp and event set since the checkpoint, so when it
verifies, its signer chained exactly those instructions in that order, barring a keccak-256
collision. An instruction altered, inserted, dropped or reordered after it was sealed therefore
fails the replay at a seal of its run or of the next run in the interval, and the error names that
seal and its run. A run whose seals were relabelled to name the signer of the run after it, so the
two merge, fails at its first seal, and one relabelled to name the signer of the run before it fails
at its last. The replay checks the open run before it reports any later fault, so the run's failure
comes in log order. It applies a run's instructions before the seal that authenticates them is
checked, which changes only where a fault is reported, since an audit acts on nothing.
`engine replay --every-seal` checks every seal in full, as below, and with `--snapshots` in each
range.

`engine replay --snapshots <dir>` replays a log in ranges, several at once, from the daily snapshots
in `<dir>`. A trading server with `[daily_snapshots]` keeps the engine's state at the first
checkpoint of each UTC day and serves it beside the archive. Beside the state, each snapshot carries
what a replay of the log holds after that checkpoint and folds from every entry before it: the
instruction count, the running digest of every instruction and the latest instructions' digests,
the checkpoint accounting, the genesis progress, the protocol activations, the sequence number of the
latest parameters, every checkpoint's signer and root, the turn takings, the withdrawal approvals in
payout order with their latest authorizations, the approvals a checkpoint deferred, and each signer's last `pq`
seal through the checkpoint, which the encoding leaves out while no signer has sealed, so a state from
before the seals encodes as it did. It also
carries the dashboard record at the checkpoint and the chain anchors of the trading server's chart
history there. The trading server's enclave signs each snapshot with both halves of its hybrid
identity, ECDSA and ML-DSA-65, over the deployment, the offset of the snapshot's checkpoint in the log,
that checkpoint's root, the SHA-256 of the state's encoding, of the replay state and of the anchors,
each as written, and the PQ key id of its ML-DSA-65 key, and the snapshot carries that key; a start
requires both halves (below). A replay in ranges does not rest on the signature, and with
`--custody-config` it checks it against the vault's signer epochs
([post-quantum cryptography](#post-quantum-cryptography)). Snapshots of the earlier formats still
split the log: format 3, signed with ECDSA alone over the same parts but the key id, format 2,
signed with ECDSA alone over the state and carrying no replay state, and format 1, unsigned. No start
takes a snapshot of those formats. The replay splits the log at each snapshot's
checkpoint, and starts a range from a snapshot only where the log holds a checkpoint at the
snapshot's offset equal to the snapshot's, which it checks as it checks every checkpoint, and only
once the root it computes over the snapshot's state, each market's index of resting orders rebuilt
from the accounts' orders, is that checkpoint's; a snapshot of a state before `V27`, or before
custody finality, is refused. A snapshot of a checkpoint the log does not hold, as one a trading
server wrote in a tail it later set aside, starts no range, and the replay names it. When the
directory holds snapshots that carry the replay state, only those split the log, and each range from
one goes on from its state and its replay state as a whole replay would hold them there, through the
checkpoint where the next range starts. Each range checks its seals as a whole replay does, holding
them to the ML-DSA keys `--pq-key` and the attestations name, and refuses a snapshot whose replay
state carries another key for such a signer. The replay accepts the ranges only where each starts
at the checkpoint the range before it ended at, from the state that range ended in, compared by the
SHA-256 of the whole state's encoding, which binds the parts of the state the root leaves out too, and
from the replay state that range folded, compared by the SHA-256 of its encoding. So a snapshot whose
replay state is not the log's fails the replay, naming the snapshot, and a replay in ranges applies
the log as one history from genesis, as a whole replay does, barring a SHA-256 collision, and reports
the fault of the earliest range that holds one. A directory of older snapshots, which carry no replay
state, still splits the log: there, what a whole replay carries across a checkpoint besides the state
is reset at every checkpoint, such as the seal chain, or recomputed from the ranges' own results in
log order, such as the checkpoints that typed withdrawal authorizations name and the approvals
deferred before a range, and the replay does not compute the running digest of every instruction or
the checkpoint accounting. Without that digest a `pq` seal covers only its checkpoint interval, so each
range checks in full each signer's last `pq` seal of every interval. A snapshot crafted so that building its indexes or its root overflows the
engine's arithmetic stops the replay with a panic rather than an error; it never passes.

With `[archive]`, a trading server uploads each daily snapshot to the bucket as soon as it publishes it,
and removes its host's copy of one only once a read of the object from the bucket's public URL, over
TLS that ends in the enclave, gives back the length and SHA-256 its manifest line names, and the
snapshot is stamped more than `daily_snapshots.local_window` before the newest, keeping the newest of
those. Its manifest keeps every line, and it answers a request for a snapshot its host no longer holds
with a 308 to the object. `engine replay --snapshots <URL>`, a trading server's public origin, downloads
every snapshot the manifest lists at or before the log's last checkpoint, from the server or from the
object a 308 names, each only as the bytes its line names, and replays from them as from snapshots on
disk; a rotation member's start follows a 308 only to the bucket its own `[archive]` names, where it
names one, and otherwise to any object of the snapshot's file, which it checks as any other. The snapshot
files and the manifest are the host's. A host can remove or alter a snapshot before its upload, as it
can remove one at any time, and the upload sends only the bytes the file's line names, so an altered
file creates no object. A line whose file name is not the one its offset gives names no key: however
many lines share that name, none is uploaded, read or removed, and the name pages
`daily_snapshot_unreadable`. Wherever a reader takes a snapshot from, it checks it as above, and it
fetches, writes or redirects to a snapshot only under the name its offset gives.

A trading server starts from its newest usable daily snapshot, no later than the newest one whose
frozen copy of the chart history it holds, and the log's segments on its host after the snapshot's
checkpoint, and reads none of the log before it; nor does a rotation member's
replica, a standby's copy, a handover successor's copy, or the re-derivation of the financing rows of a
rollover after the checkpoint. Two reads still need older segments: a posted log head older than the last 65,536 instructions
before the snapshot's checkpoint, whose links the snapshot carries, is checked by hashing the log's
instructions from the head onto the checkpoint, and a rebuild of the account history index re-derives its
rows from the newest daily snapshot before each command it takes. The log's local window keeps the segments
from the newest snapshot's checkpoint and from that of the newest before the history's retention whose file
hashes as its listing says, and a new history index on a log whose oldest segments left the host starts after
the latter, first putting back from the archive's bucket the segments from there that the host lacks, as after
the retention grew. A start that reads the log from a posted head the window removed segments after, as after
head posting stalled for longer than the window, puts back every segment the window removed first, and so does
every whole replay of a copy, newest first, so the host's segments stay one run. With `[snapshots]`, whose
history index rebuilds and repairs from the log's start, the window does not run. A usable
snapshot is one
of the current format, which carries the replay state and the hybrid signature, whose checkpoint the
log holds signed, its signature verified, by the address the vault names at its sequence number (the
signer of the checkpoint the vault accepted there, or else of the checkpoint the vault finalized,
which the snapshot rests on; under mock custody, the trading server's own key), whose own signature
is by the pair the vault records for that checkpoint: that address, whose ECDSA signature must
recover, and the PQ key id of the signer epoch the vault took the checkpoint under, whose key, the one
the snapshot carries, must verify the ML-DSA signature. So a key the vault has since retired vouches
for none, nor does an address the timelock installed again under another ML-DSA key for a checkpoint
of its later epoch, nor an epoch the vault records no ML-DSA key for, and a
snapshot whose ML-DSA signature is stripped or altered is passed over, never read as classical. Its checkpoint must be at or before
the checkpoint the vault finalized, have the root the vault accepted where it accepted one at that
sequence number, and be the one the log on the host holds at the snapshot's offset. The
signature is checked before the state or the replay state is decoded. The start then computes the
root over the snapshot's state, which must be its checkpoint's, checks that the replay state stands
for that state and checkpoint, and replays the log after the checkpoint as a whole replay does: each
instruction's seal from the checkpoint's link on, each later checkpoint's signature and root, and
each later withdrawal authorization, whose checkpoint may be one the snapshot carries; for a recovery
pinned to the vault's signer history, a checkpoint before the snapshot that such an authorization
names is taken from the vault. What the start takes on trust is the state and the replay state at
the snapshot's checkpoint, on the word of the pair that signed that checkpoint; the log after it is
checked as before, and a posted log head at or below the checkpoint is bound to the running digest
the snapshot carries. A snapshot whose signature, root or checkpoint does not pass is passed over for
the next newest, three at most; one whose state's root or replay state then does not check gives way
to a whole replay, as does the start when none passes; each is paged with Warning
`snapshot_start_refused`. Its dashboard record continues from the one the snapshot carries, and its chart
history from a frozen copy of the cache the marks task wrote at the snapshot's checkpoint, which the
start takes only when every chain matches the anchors the snapshot carries and the copy's rows are the
ones whose root the snapshot carries. That root is a Merkle-Patricia trie root over every row, keyed by
its market, resolution and bucket, which the marks task computes from the copy after checking each
row's tag under the key that wrote it. The start computes the root again from the rows as it imports
them, in one transaction that commits only when the root matches, so a row that the host changed,
added, removed or moved, before the start or while SQLite reads the file, leaves nothing imported. The
check needs no key, so a start under new keys on the same host keeps the chart history. A snapshot
written before it carried the root is taken only when every row authenticates under the cache's key. A
copy that does not pass is set aside with Warning `marks_cache_rebuilt`, and the chart history before
the snapshot is then lost until a provider backfill restores what it can.
The marks task writes the copy after the marks of every instruction through the checkpoint and before
any later one. With `[snapshots]`, a start with no recovery cache that verifies replays the whole log,
as it rebuilds the account history index from the whole log, which must index only what the start
verified; with `[daily_snapshots]` too, a start takes only a recovery cache that carries the replay
state, so the daily snapshots go on after it.

The segments before the snapshot's checkpoint are what the host says they are, but for those the
trading server checks: a replay from the snapshot reads none of them, and without `[snapshots]` no
signed catalog vouches for them. Once it has started, the trading server checks, on a thread of its
own, the instructions before the checkpoint whose links the snapshot carries, the last 65,536, that
the log on the host holds, from the first after the activation of the protocol version that keeps
every withdrawal approval in the engine: each must extend the link before it as the snapshot says,
which binds its bytes, events and seal; each checkpoint among them must follow its own instruction,
with the root the snapshot carries for it, and none the snapshot carries may be missing; each
withdrawal entry must follow its approval and the checkpoint its authorization names, with that
checkpoint's root, where both are among the instructions checked; and each checkpoint and withdrawal
entry must be signed by a recorded signer. A whole replay checks no more of where a withdrawal
authorization sits, and neither checks that every one is present. Nothing the trading server vouches
for is read from before the first instruction it checked, which is the one after the snapshot's
checkpoint until the check ends: a stream's backfill from earlier is refused with 400, naming the
public archive, as one from before the log's first segment on the host is, and a financing charge's
rows are checked against their file only from there on. A rotation member or a standby whose copy
trails that instruction is refused too: it then fetches the completed segments past its copy's head
from the public archive and its mirrors, takes each entry after the head only once its seal and link
continue the copy, as a streamed entry's must, a member's replica applying it first, and follows the
stream again from the new head, which a segment of 10,000 instructions brings within the checked
range. The archive, whose answers are not signed, serves the segments as the host holds them, which
anyone checks by a replay. A rotation member's or a standby's copy fetched from an archive mirror may
hold altered segments before its snapshot. It never serves them, and a whole replay of the copy, as
when no snapshot passes, refuses them.

What each replay trusts: a whole replay trusts, for checkpoints and withdrawal authorizations, the
signer it pins, the attested signers, or the vault's signer history, and computes everything else
from the log. A replay in ranges trusts the same, and nothing a snapshot says: a snapshot changes
only where a range starts, and its replay state must be the one the range before it folded. With
`--custody-config`, no range starts after the vault's finalized checkpoint.

A replay in ranges is projected, not yet measured, to take about 25 minutes for 30 days of launch
flow, the expected mix of prices and orders, at 100,000 accounts, about 246 million instructions, on
a machine with 20 physical cores and 64 GB of memory, with `--signer` and `--pq-key`, or `--attestation`. The
projection takes about 79 CPU-microseconds an instruction with run-end seal checks and about 40
CPU-seconds to load and root each day's snapshot, about 20,800 CPU-seconds in all, and assumes each
range keeps about 1.6 cores busy as one replaying alone does. The default runs one range for every
two physical cores, ten here, each taking the next day as it finishes. A range replays no faster
than one core applies its instructions, so more cores shorten the replay only while there are days
to share among them, and ranges that slow each other lengthen it: at 10,000 accounts, an hour of
flow replayed whole in 78 seconds and in eight ranges on seven jobs in 32, on a shared machine. Each
range holds an engine of its own: seven at 10,000 accounts peaked at 0.9 GB together, so a range at
100,000 accounts holds about 1.3 GB, and memory bounds `--jobs` as cores do. With `--custody-config`
the replay first scans the log for the checkpoints to ask the vault about, reading its segments one
per core at a time and parsing only what are not instructions: at 10,000 accounts it took 0.2
seconds where a whole read took 18, and at 100,000 accounts it reads about 390 GB from disk, a few
minutes at a fast disk's speed.

A trading server's recovery, the log-head prefix pass, the startup history rebuild, a member's
replica build and a taken copy's replay check every seal in full, since each goes on to sign over,
or hold as its own, the running digest of every instruction that log heads carry (below), which
reads each seal's bytes. A replay that checks every seal checks them on a pool of threads, one per
core unless `node.replay_workers` or `engine replay --replay-workers` sets another number. A second
reader of the log's files finds each sealed instruction ahead of the replay, and the threads check
its seal while the replay applies the instructions before it. The replay applies an instruction only
once its own seal has been checked, and in log order. It uses a thread's verdict only for the seal
and the chained digest that it computed itself from the instruction it applies. Any other seal it
checks itself, and once the second reader passes an instruction the replay never reaches, it checks
every later seal itself. A host that serves different bytes to the two readers therefore changes
only which thread checks a seal, and a seal that fails stops the replay at its instruction with the
same error. A log that cannot be read a second time, such as a pipe, is checked entirely by the
replay's own thread.

A replay of a whole log, as `engine replay`, a recovery and a taken copy's replay read one, also
makes its own read, which checks and parses the log, on a thread of its own, and applies each
instruction on another in log order, so a fault in the log stops the replay at the same entry with
the same error as a read on one thread would. It computes its state roots on a third thread once the
engine holds its state tree. At each checkpoint it reads that root's leaf writes from its own state
and hands them to that thread, then applies the next instructions while the thread hashes them. It
compares each root with its checkpoint's before the next checkpoint, before it reports an error of
its own or of its read, and before it finishes, so a root that differs fails the replay at its
checkpoint with the same error, ahead of any later fault. By then the replay may have applied up to
one checkpoint's instructions past it, and a recovery may have seeded its marks cache and dashboard
record from them; it serves nothing, and its next start seeds both afresh. A member's replica, which
answers for each checkpoint it verified as it passes it, compares each root at its checkpoint.

With `[log_heads]` configured, the enclave also signs log heads. A log head states the sequence
number of the newest instruction the trading server has released, and a running digest of every
instruction up to it. Checkpoints do not reset the digest, so a posted head commits to the whole
history. A dedicated relayer posts each head to the `LogHeads` contract. The contract checks the
head's signer against the vault's `checkpointSigner` and `signerEpoch`, and keeps the highest
sequence number for each signer epoch, which is the period during which one signer is installed in
the vault. Each post names the previously accepted head it extends, so a longer divergent copy
cannot replace the anchor without containing it. Each head carries an ML-DSA-65 signature beside its
ECDSA one, which the contract checks on chain only where a head does more than move the heartbeat
clock, and the trading server and the members check off chain
([post-quantum cryptography](#post-quantum-cryptography)).

The digest reads each instruction's seal as the 65 bytes that its signature holds, however a copy
writes them, so a copy of the log holds its writer's digest. A trading server takes a copy of another
trading server's log when a successor restores it from an archive or a predecessor, when a rotation
member follows the operator, and when a standby takes over. It refuses the copy if an instruction
that a checkpoint covers carries no seal, or a seal by a key that the vault never recorded. An
instruction of that kind after the copy's last checkpoint is refused by a handover's and a
takeover's replay. A member's replica instead keeps those instructions in
`<log_dir>.unaccepted-<seq>`, raises the Critical alert `copy_tail_unaccepted`, and cuts the copy back
to its last checkpoint. The operator's stream then refills the copy.

A rotation member whose copy is empty backfills it from the archives of the operator it follows and,
with `[daily_snapshots]`, starts its replica from the newest snapshot, of those it holds and those the
archives list, whose checkpoint the copy holds and the vault has finalized, and whose state is from
before the turns of the member in office began, the first of the turns in a row that the finalized
schedule draws for that member at trusted time. A member that has held the log before takes none
after the last instruction its account history index took, so its replica passes where its index and
its chart history stopped. It fetches a listed one
whole, checking its length and hash against its listing, and takes a snapshot only when its signature,
which it checks before it decodes the state, covers the state's bytes and is by the key that signed its
checkpoint, a key the vault recorded, and the copy holds that checkpoint at the snapshot's offset. It
tries the three newest in turn, removes a fetched one it refuses, and fetches an archive's copy of a
held one it refuses. A copy that credited a deposit or approved a withdrawal before custody finality is
replayed whole, as for a recovery cache. Before that checkpoint it applies
nothing: it checks every instruction's chained digest and
seal, every checkpoint's signature and sequence number, and every withdrawal authorization, as a whole
replay of the copy does, and computes from the instructions and the events their seals cover what that
replay carries across the checkpoint besides the state: the running digest of every instruction, the
checkpoint accounting, the approvals still to pay in payout order with their latest authorizations,
and who sequenced each range. Its replica then applies the snapshot's checkpoint, computing the root of
the snapshot's state over every key, each market's index of resting orders rebuilt from the accounts'
orders, which must be the checkpoint's root, and replays the copy from there. A thread of its own then
applies the copy before the snapshot to an engine of its own, checking each instruction's events, and
keeps the financing rows of the rollovers there for the member's history index, which a whole replay
would have kept as it went; a turn that comes first leaves the rest to the history index, which
replays the log for them. The marks history it folds starts at the snapshot, so for the markets the
provider backfill does not cover it serves log-derived marks from there until a whole replay at its
next start. A member that follows fetches that backfill only for the stretches its marks cache lacks, which it reads from the
cache file without the cache's key. A host that alters the file can make the member fetch more or less than it lacks.
If the member leaves a stretch unfetched and the cache it later imports already records that market's backfill as
complete, the trading server serves no provider history for that stretch until its next full replay. This costs
only the history shown on a chart. Nothing that the public log proves is affected.
`snapshot_start_refused`, and the replica replays the whole copy instead, which refuses a faulty copy
for itself. What the member trusts is the state at the
snapshot's checkpoint, on the word of the vault-recorded key that signed that checkpoint and the
snapshot, as the vault and every exit trust that checkpoint's root; a fault of that enclave carries
into the replica as it carries into the vault, and a whole `engine replay` finds it. A member whose copy
holds instructions rebuilds its replica by a whole replay, as every later start does.

Before a restarted trading server writes anything, it reads the posted head through the custody RPC
quorum. It refuses to start on a log that lacks that head, and raises the Critical alert
`log_rollback`, naming the missing range or the sequence number whose digest differs. It first checks
the head's ML-DSA signature, read from the log the head's post emitted. A head whose signature fails
refuses no start: the trading server raises the Critical alert `log_head_pq_invalid` and checks its
log against the signer epoch's newest head whose ML-DSA signature `LogHeads` verified instead. A start from a
snapshot at or past the posted head hashes the instructions after the head, through the snapshot's
checkpoint, onto the head's digest, and requires the digest the snapshot certifies: a match proves
the snapshot's history holds the head, and none of the log before the head is read. A posted head
that overtakes the running trading server, at a higher sequence number or with another digest at a
sequence number it retains, freezes sequencing once its ML-DSA signature verifies. One whose signature
fails freezes nothing and raises `log_head_pq_invalid`.

Known limits:

- `engine replay` checks the seals between a run's first and last only for their form, since the
  chained digest leaves seals out. A log whose signatures there were altered, their signer and
  deployment kept, replays to the same state, events and roots, but its running digest, which reads
  each seal's bytes, differs from its writer's and from any posted log head that covers it. So does
  a log in which the seals of a block of instructions between two runs of one signer were relabelled
  to name that signer, although that signer's last seal chains them. `engine replay --every-seal`
  refuses both, as every replay that checks every seal does.
- These checks reach only as far as the vault's checkpoints and the posted heads. Within that reach,
  whoever runs the trading server can choose after the fact whether its own recent instructions
  happened, by holding a sync or by cutting the log back, as the items below describe.
- **Holding a sync.** The host can hold a batch's sync to disk while it watches the market, then let
  the sync finish or kill the trading server. Until the batch is durable, nobody outside has seen
  it, and a batch that the restarted log lacks never happened.
- Once the oldest unsynced batch has waited 5 seconds, the trading server accepts no further request
  and raises the Critical alert `log_sync_held`. Nothing is stamped behind a held batch, so a hold
  of the log's disk alone is raised within 5 seconds.
- The log's batch syncs also wait behind other writers' buffered data on their disk, and a flush of
  hundreds of megabytes held them for 200 ms to over a second. A production build therefore refuses
  a log directory on the same device as the history index, the marks cache, the recovery caches or
  the daily snapshots. The check reads device ids at load, so it does not see two volumes that share
  one physical drive.
- The alert's webhook page is first written to the alert outbox on the same disk, so a hold of the
  whole disk delays it, and a kill during the hold loses it. Meanwhile the `engine_log_sync_held`
  gauge, served from memory on the metrics listener, reports the hold (`EngineLogSyncHeld`),
  although a host that holds the disk can also answer for that listener.
- **Disk space.** The trading server reports each store's bytes and each data volume's free space, and
  raises `disk_space_low`, `disk_space_critical` and `storage_unreadable` from them. The host reports the
  sizes and its clock times the growth, so a host can show a volume as empty or full. The figures are for
  the operator, who runs the host; no engine rule, checkpoint, client answer or signature depends on them.
  A host that fills or stalls the log's disk is caught by `log_sync_held`, not by these figures.
- The snapshot capture's sync, the checkpoint's catalog maintenance, a rotation's catalog fold and a
  handover's segment seal are written on the thread that processes instructions, outside the
  5-second bound. A hold there also stops sequencing, and raises `sequencer_stalled`.
- What a hold can gain the host is bounded as its ordinary trading is. Its instructions are still
  priced at their stamps under the size, stress and toxicity rules, and the house's exposure caps
  still limit what it can open.
- A hold lasts only as long as the host stalls every reply and every new stream entry, which every
  client sees. The signed heartbeats keep naming the old head unless the host also holds the
  network.
- Posting log heads does not close this gap, because nothing anchors a batch before it is released.
  A host that kills the trading server before a post can withhold that post too.
- **Cutting the log back.** The host can cut the log back and restart the trading server, erasing
  instructions that it had already answered and streamed. With `[log_heads]`, a cut goes undetected
  only if it removes nothing at or below the latest posted head.
- Heads are posted at most once per `log_heads.interval`, which is an hour by default, and only when
  the head has moved. While a turn names the operator, heads are posted twice per heartbeat interval
  instead, as [liveness and promotion](#liveness-and-promotion) describes. To pass
  unnoticed, a cut must land within about one posting interval, plus the time to include a post on
  chain, of the log's end. A host that stalls or withholds the poster's submissions extends that
  window by however long the tail stays unposted.
- The running trading server adopts an on-chain head as the parent of its next post only when the
  head's digest is the one its own log holds at that sequence number, since a second copy of the key
  signs correctly too. A head at a sequence number for which it retains no digest is not adopted, so
  its posts fail (`log_head_post_failed`) and the head stalls (`log_head_stalled`) until a restart
  checks the posted head against the whole log.
- `log_head_stalled` is raised once the head has not advanced for three posting intervals, or for
  two with `operator.rotation_enabled`. While a turn names the operator, a posting interval is half a
  heartbeat interval, so the alert is raised after one heartbeat interval. The count runs in trusted
  time from a stamp that recovery authenticates, which is the stamp of the head that startup checked
  or, while no signer epoch of this key holds a head, the stamp of the checkpoint the vault has
  finalized. The count starts once the restarted poster's first post has had a posting interval to
  be included.
- Neither cutting the log back nor restarting less often than once per posting interval therefore
  keeps the alarm quiet. A host that restarts the trading server more often, with each stop shorter
  than the minute after which the alert for a stopped trading server fires, does keep
  `log_head_stalled` quiet. Blocked submissions still raise `log_head_post_failed`, and every start
  is logged.
- While no signer epoch of this key holds a head, the bound on a cut is the vault-finalized
  checkpoint's, as without `[log_heads]`. A restart then counts from the newest such checkpoint.
  Restarts spaced more closely than the number of posting intervals that the alarm counts therefore
  keep it quiet while checkpoints finalize.
- Without `[log_heads]`, a cut goes undetected only if it removes nothing at or below the latest
  checkpoint the vault has finalized. A cut below a later checkpoint that the vault accepted but has
  not yet finalized shows when the checkpoint poster next compares a checkpoint with the vault. The
  first such conflict raises the Warning `checkpoint_post_failed`, and a repeat raises the Critical
  `checkpoint_conflict`.
- A cut after the latest checkpoint the vault accepted goes unnoticed by the trading server.
  Checkpoints go out about once per finality delay of the custody chain, so about two finality
  delays of instructions can be erased while checkpoint delivery is healthy. A host that stalls or
  withholds the poster's submissions extends the window by however long the tail stays unanchored.
- Clients keep the signed replies and frames they received, but the trading server does not compare
  them with the restarted log.
- **Segment boundaries.** A crash can leave the log's newest segment empty, because a segment is
  listed before its first instruction is durable. A checkpoint, a payout authorization or an
  inherited withdrawal's signature must follow an instruction in its segment, so the trading server
  writes none of them until the next instruction is sequenced. A host that times a crash there can
  delay those entries until then. It cannot erase or reorder any of them by doing so, and the
  delayed entries are written afterwards.
- **A standby's check.** A standby, a trading server that follows the operator's signed stream into
  a copy of the log, does compare. It takes an instruction only when its seal continues the copy and
  is the followed enclave's, or one that a checkpoint in the copy names, so history sealed before a
  handover still extends it. Each stream it resumes must first repeat the copy's last instruction
  and every entry after it exactly, with each signature and signer compared as the bytes it holds.
- **A standby's cold start.** The completed segments that a standby backfills from the archive, its
  bucket and its mirrors first, are checked only by hash against the manifest that the answering origin served.
  Before the standby first follows onto them, it replays them as its takeover would replay them. A
  copy that does not replay, or that a mirror cut short of its first checkpoint, is set aside, the
  standby raises the Critical alert `standby_backfill_refused`, and it backfills again from the
  operator alone.
- When the operator's log no longer holds what the standby copied, the standby raises the Critical
  alert `operator_log_rollback` through its own alert routing, naming the range, and keeps its copy
  unchanged to restore from. The signs are a signed heartbeat behind the copy, a repeated
  instruction that differs, or an instruction that does not chain. The standby's check reaches only
  as far as what it received, so it detects only a cut that removes instructions it had received.
- **Signer changes.** Posted heads are kept per signer epoch, and a new signer epoch starts with no
  posted head. A standby's takeover, which drops the outgoing key's tail by design, is therefore not
  refused.
- **Rollbacks.** A cut back to a checkpoint that drops instructions, a standby's at its takeover or a
  takeover's first start under the new key, keeps the rollback, the checkpoint and the span of
  sequenced time dropped, in a file beside the log, synced before the cut runs; a later cut keeps the
  span running to the later end. The start records it as its first instruction, before the catch-up its
  gap owes, or, on a log whose version does not record one yet, right after the activation that
  brings that version, and every market then reopens through its pre-open window, in which nothing
  executes. The file is removed by a later start once the log records
  it. It is host storage: a start honours it only when the log holds its checkpoint at its root, or, where
  it holds no checkpoint at its seq, as after a promotion's cut, a `pq` seal there, the
  instruction there carries its stamp, and only the trading server's own administrative instructions
  follow; a host that forges one can hold the markets in their windows, as stopping the server would,
  and name that span in the notice, and one that deletes it before the start leaves the rollback
  unrecorded. A promoted member resumes from its copy, cut back to the outgoing signer's last seal
  rather than to the vault's checkpoint, and that cut is a rollback too: when it drops instructions,
  the few seconds of acknowledged ones (see Log heads, confirmations and promotions), the member keeps
  the rollback beside the copy before the cut runs, naming the seal's instruction in place of a
  checkpoint and no root, and records it as its first instruction with the state root its own replica
  stands at, kept beside the copy for every later start, so every market reopens through its window.
  Where the log holds no checkpoint at the record's seq, the record stands on a seal there and a root,
  which a later start takes from the file: a host that changes the file can hold the windows, name the
  span and name another root in the notice. A promotion whose cut drops nothing
  records none.
- A key that `setSigner` reinstalls, as after the guardian retires it, also starts a new, empty
  epoch. While that epoch holds no head, startup walks back through the earlier epochs the key
  signed and checks the newest head any of them holds, all at one block that the custody quorum
  agrees on. The reinstalled key's own earlier head therefore still binds its log.
- A promoted member checks its log against the vault at the latest block, not at finality, because
  it starts before its promotion is final. It accepts the vault's latest checkpoint when that is the
  checkpoint its promotion fixed, or one its own key signed.
- The trading server trusts the RPC endpoint that carries its checkpoints for the vault's state, and
  the deposit quorum does not protect that endpoint. A checkpoint signature's named signer must be
  checked against a trusted attestation or the vault's authorized signer.
- **Snapshots and local stores.** Optional recovery snapshots require attested signer pins
  provisioned independently, each an enclave's address and its ML-DSA-65 key's PQ key id, and they
  authenticate the complete snapshot, its deployment and its checkpoint. A recovery cache, a history
  head and a catalog head each count only when both halves of their signature verify under a pin: the
  ECDSA signature recovers the pinned address over a digest that names the key id, and the ML-DSA-65
  signature verifies under the key the file carries, whose id the pin names. One signed with ECDSA
  alone, as an earlier release wrote them, is ignored under `snapshot_rejected` or
  `history_head_rejected`, and the start replays the whole log. A snapshot also carries each withdrawal approval still unpaid at its checkpoint, with
  the latest authorization the log holds for it, and leaves out those custody's finalized evidence
  showed paid. A start from it checks each authorization logged after the checkpoint against the
  pinned signer and a checkpoint root that the snapshot or the log holds, not against the vault's
  signer-epoch history, which only full replay reads. With snapshots, account history and the
  segment catalog are read and updated only through proofs against roots the trading server signed.
  A snapshot's account history may trail its checkpoint. A start then hashes the log's instructions
  between them onto the history's signed instruction-prefix digest, requires the snapshot's signed
  digest, and refuses the snapshot otherwise; the history index takes those instructions again from
  the log, through the segment catalog's proofs.
  Their signatures establish integrity, not freshness, so the same independent check against custody
  applies, and a full `engine replay` checks the log segments a snapshot skipped.
- A read of the authenticated account history checks each value, and each node along its proof,
  against the signed root. A stored node that no read or update uses is checked by the next update
  that rewrites its parent, so corruption there is found then and not before. The file finds a
  namespace's rows by a small number it keeps beside them. A host that changes that number makes
  reads find other rows, which fail their proofs as any rewritten row does.
- The host can withhold, omit or replace the daily snapshots it serves, and a day on which its
  writer is still busy with the last snapshot has none. A replay in ranges accepts a snapshot only
  at a checkpoint the log holds, so this makes the replay slower, down to a whole replay, and never
  makes it accept a state the log does not produce.
- The alert outbox keeps pages on the host's disk. It checks their schema and rows, but cannot
  detect their deletion or rollback, and its age budget across restarts uses the host clock.
- Without snapshots, the account history index is read from the host's disk with only its schema and
  integrity checked, and its rows are not authenticated. It is matched to the log by one
  instruction, the newest it has taken, and the time its pages give for where their history begins
  must be that instruction's, which a start checks. SQLite reads it in defensive mode, and each event it
  serves names its place in the log, where anyone can check it. An index behind the daily snapshot a start
  went on from, as one rebuilt after its directory was removed, catches up through the host's
  segments before the snapshot, which the start did not check, and derives the financing rows of a
  rollover there from them; the index trusts the host's disk either way.

## The log's archive

With `[archive]`, the trading server keeps the log in a bucket in object storage as well as on its
host, so the log stays public whatever the host keeps. The bucket holds the log in ranges of 10,000
sequence numbers, each compressed with zstd at a key named for its custody chain, its vault and its
first sequence number, so no two logs share a key. A range holds the lines of every entry whose
sequence number it covers, in log order, so every trading server builds the same bytes for it, however its own
segment files are cut; a read-back that spells the same entries otherwise, as a copy backfilled from
another archive may, counts as the same range. The trading server uploads a range
only once the vault has finalized a checkpoint past its last sequence number that its own copy of the
log holds at the vault's root, since nothing at or below that checkpoint is ever rewritten in the
vault's history, and a copy that holds another history after an earlier checkpoint uploads none of
it. It builds a range only from segments checked against the listing its log writer publishes. It counts the range as archived only once a read of its object
from the bucket's public origin, over TLS that ends in the enclave, decompresses to those entries.
Every upload is create-only, and the bucket's lock keeps each object under `log/` from being
replaced or deleted, whoever holds the keys. The trading server writes keys of three kinds: a range's,
worked out from its first sequence number, a tail's piece, below, worked out from its checkpoint's
sequence number and root and its own first sequence number, and a daily snapshot's under
`snapshots/<chain id>/<vault>/`, named by the offset its manifest line gives. Each upload refuses,
before any request, a key that is not a plain file name directly under its own prefix, a tail's being
the directory named for its checkpoint, so no name the host writes leads an upload out of it or onto
another object's key. The bucket is not trusted: a reader replays what it reads, as it does any copy
of the log.

Readers take the log from the bucket's public origin themselves, and the enclave relays none of it.
A listed segment that the host no longer holds is redirected to the bucket's object for the range
that holds its first sequence number. A reader works out each key it needs from the sequence
numbers it needs, and checks each range it reads: the range must decompress within a bound, and it
must hold its own sequence numbers in order, from the first. A segment rebuilt from the ranges is
taken only if its length and SHA-256 equal its manifest line, as for a segment that a trading server or a
mirror serves. A copy built from it then replays before anything relies on it: a standby's and a
member's copy, a successor's copy at a handover, and a replay from the archive's URL. That replay
checks the command seals, the links and the checkpoint signatures by recorded signers, and, with
`--custody-config`, the vault's history. Backfills read the bucket first and fall back to the trading
servers' origins, mirrors first, on any failure. A `404` for a key that a reader needs means the object is
missing, never that the log ends there, since a cache in front of the bucket can answer a stale
`404`: past one, the reader asks the trading servers first and asks the bucket again for a segment that no
trading server serves. A segment that no source serves pages `archive_segment_missing`, and the read fails.

The bucket alone holds the log through the vault's latest checkpoint, which is what the exit needs once
every operator's host is gone. The ranges stop below the vault's finalized checkpoint, and the
vault's latest checkpoint is one of the checkpoints the trading server holds from that one on: a paced
checkpoint is signed only once its parent is final, and a handover's, a shutdown's or a protocol
activation's checkpoint may come between them. For each of those, the
trading server uploads the checkpoint's tail: pieces shaped and named as ranges, under a key named for
the checkpoint's sequence number and root, from the first range the bucket lacks to the checkpoint's
own, whose piece ends with the checkpoint's entry. It finds the checkpoints by reading its log as the
log writer publishes it, the open segment's flushed prefix checked against the hash the writer
publishes, and uploads a tail as soon as its log holds the checkpoint, before the vault has it, each
piece create-only and counted only once a read from the public origin gives back the same entries.
A reader takes the vault's `latestSeq` and `latestRoot`, reads the bucket's ranges until the first it
lacks and the tail's pieces from there, and keeps the lines up to the checkpoint's entry, whose root
must be the vault's; the log it builds then replays, its commands rebuilding that root, before
`engine exit-proof` builds a proof from it. A checkpoint that the vault never takes, as a superseded
copy's, lands under a key that names its own root, which no reader derives from the vault. A tail
that still waits once the vault has finalized a later checkpoint is dropped. A copy
that has stopped at a range that reads back otherwise, or that the vault's history has superseded,
uploads no tail.

With `archive.local_window`, the host keeps that much of the log, in sequenced time, and leaves the rest to
the bucket. A completed segment leaves the host, oldest first, only once the bucket holds every range it holds
sequence numbers of, as the trading server's own uploader counts them; every command of it is older than the
window, counted back from the newest segment's first command, the log's own stamps and never the host's clock;
it ends before the checkpoint of the newest daily snapshot a start may go on from, and of the newest one stamped
before the history index's retention whose file hashes as its manifest line says; a read of its sequence numbers from the bucket's public origin, made just
before it leaves, gives back the bytes its manifest line names; and no reader of the log inside the trading server
holds it, which its removal checks under the lock a reader takes its hold under. A stream client's backfill takes
no hold, so a client cannot keep a segment on the host: one that reaches a removed segment fails, naming the
archive. So the archive holds every
segment the window removes, as its manifest line names it, and a segment holding a sequence number of a range not
yet whole, or not yet finalized, stays, as does one whose commands the bucket holds only in a checkpoint's tail:
a log that stops for good keeps its last segments. A listed segment that
the host must keep and lacks is put back from the bucket or a mirror, taken only as its manifest line names it,
and one that no source gives back pages `log_segment_missing`. A start that replays the whole log, or a member's
replica built from its whole copy, first puts back every segment the window removed, from the bucket, and replays
it as it replays any copy.

Known limits:

- The host can withhold an upload or its read-back, which the trading server then never counts as
  archived, and pages `archive_upload_lagging`; it never makes the trading server wait. The host
  keeps every segment the bucket does not hold meanwhile.
- The host can remove any segment itself, as it can alter any file. The window adds no way to lose
  one: a segment it removes is in the bucket as its manifest line names it. A segment the host
  removes before the bucket holds it pages `log_segment_missing` until a member's copy uploads its
  ranges or a mirror serves it.
- The endpoint, the bucket and the public origin are in the attested configuration, so the host
  cannot point uploads or their read-backs elsewhere. The trading server signs uploads at the host's
  clock, so a skewed clock only makes the bucket refuse them.
- The trading server takes the vault's finalized checkpoint, its sequence number and root, from the
  checkpoint endpoint, which it trusts for the vault's state, as the checkpoint poster does. An
  endpoint that names a checkpoint the vault has not finalized, at the root a trading server's own copy holds,
  can have a range uploaded that a takeover then rewrites; every trading server then stops at that range with
  `archive_object_mismatch`, and none uploads a second version of it.
- A holder of the bucket's keys can create an object at a key the trading server has yet to write.
  The lock then keeps it there: the trading server never counts that range as archived, pages
  `archive_object_mismatch`, uploads nothing past it, and keeps the log on its host; readers refuse
  the object when they replay it. Only the deployment's owner and its members hold the keys.
- A segment file the host altered or removed before its range's upload fails the listing check, and
  the trading server uploads nothing past it until the file is restored.
- The trading server redirects a listed segment that its host no longer holds whether or not its
  ranges are in the bucket yet. A reader then finds the object missing, pages
  `archive_segment_missing` and fails, so a host that drops a segment before its upload denies
  readers that segment but cannot alter it.
- A replay from the archive's URL checks only what the archive lists. Without `--custody-config`,
  an archive cut short, or a trading server that stops listing its last segments, replays to a shorter log;
  with it, a log that ends before the vault's finalized checkpoint fails as truncated.
- A rebuilt segment must spell its entries as its manifest line's bytes do. Where the bucket's
  range was uploaded from a copy that spells them otherwise, as a copy backfilled from another
  archive may, the reader takes the segment from a trading server, and fails where none holds it.
- The bucket holds the log through the vault's latest checkpoint only once that checkpoint's tail is
  up. A host that withholds the upload, or that is gone before it, leaves the bucket short of the
  vault's latest checkpoint until another member uploads the tail from its own copy; if every member's
  host is gone first, the bucket alone never holds the log through that checkpoint, and a reader
  fails, naming the object it lacks. A tail that waits pages
  `archive_upload_lagging` once it has waited `archive.lag_alert`.
- A tail starts at the first range that the bucket lacked when its uploader built it. A reader that
  meets a stale `404` from a cache for a range below that fails, naming both objects, until the
  cache's entry expires.
- A holder of the bucket's keys can create a tail's object first, at a key a reader derives from the
  vault. The lock keeps it there: the trading server pages `archive_object_mismatch` and uploads no
  more of that tail, and a reader's replay refuses it, so the bucket alone no longer serves that
  checkpoint. Only the deployment's owner and its members hold the keys.

## Deposits

The trading server credits a vault deposit only when a strict majority of at least three independent
RPC providers, as configured, agree on the deposit, the block hashes and finality. Reads are
compared at the same block height. An empty answer for a range of blocks counts only if the
answering provider serves the range's final block. A provider excluded by a poll's identity vote
cannot vote again, and exclusion never lowers the configured majority, so a provider on the wrong
chain paired with a malicious provider that mirrors its answers is rejected. A dissenting or
unavailable provider raises an alert. A lost quorum raises a Critical alert and pauses crediting,
while trading continues.

A deposit can be traded once Arbitrum's sequencer has confirmed it, which is the `latest` block less
the configured confirmations. Its principal can be withdrawn only after Ethereum finality, which is
the `finalized` tag. A trading server with real attestation refuses any other pair of tags. Exact
receipts, unfinalised principal and finalised scan progress are deterministic state in the log, so
the host's scan cursor cannot move them.

The scan reads each window of blocks once. A strict majority of the providers must agree on the
window's deposits together with the hash of its last block, which each provider reads before its log
read. They must also agree on the vault's deposit count in that block, read by its hash, and on the
header of every block a deposit is in, whose hash must be the deposit's. The window's last block
becomes the boundary.

Each poll reads the header of the boundary it started from again and compares its hash with the one
stored. Each provider reads that header after its own log read for the poll's window, and the quorum
votes on the window and the boundary as one answer, so no majority can join a window from one branch to
a boundary from another. A window joins the scan only once its boundary holds. A block's hash commits to
its parent's, and so to every block below it. A reorganisation at or below the boundary therefore
changes the boundary's hash. One above the boundary changes no block the scan had read. On a mismatch,
the scan walks back through the stored window ends, halving the stretch each time, to the highest end
that still matches, and reads again from there. A walk that a failed read stops sends the scan back to
the finalised frontier instead, so a mismatch once seen is not forgotten. Reconciliation then moves or
reverses whatever the new chain does not hold. A reorganisation deeper than every stored end sends the scan back
to the finalised frontier. That frontier's header is read each poll, and a change to it is refused as
inconsistent. One boundary read a poll therefore detects every reorganisation of blocks the scan has
read that is still in place at the poll. Reading every block's header found the same reorganisations,
and a block with no deposit changes no state.

What the boundary read does not catch is a strict majority of providers that each answer one poll's
window from a new branch and the boundary, read after it in the same answer, from the branch the scan
holds, as backends behind a load balancer can during a reorganisation. The stored window ends then come
from two branches, and the next boundary read matches only the newer one.

Principal is therefore released only against the block the release tag names, or against the scan's
end when the headers above the end, read through the quorum, link it to that block. The trading
server executes its reads in that block by its hash, so a scan that differs from the chain the tag
commits to is never released. The finalised frontier moves only to that block, once the scan covers
it. Before it moves, the trading server reads, in that block, the vault's deposit count and its
record of every deposit it releases: the payer, amount and beneficiary. It also reads the header of
every block such a deposit is in. On any difference, it scans again from the finalised frontier. A
deposit credited from a window that straddled a reorganisation, or from providers answering from a
branch the release tag has left, is therefore reversed or moved, as after any reorganisation before
finality, at the latest once the release tag passes its block, and never released.

When the quorum proves that a deposit was reversed before finality, the engine debits it once,
raises a Critical alert, and runs the usual close-out, writing off against the house any loss on an
account left with no positions. Positions without a price wait for one, and a negative house net
asset value does not halt trading. A deposit is treated as reversed only when the chain has dropped
it: an orphaned deposit is debited only if no replacement appears up to the eligible head.

A deposit that a reorganisation includes again in another block, with the same beneficiary and
amount, moves to its replacement receipt, even at a changed log index or a changed vault deposit id.
A reorganisation that includes another deposit ahead of credited ones shifts each of them to a later
id. The trading server therefore applies all of one reorganisation's moves in a single command, in
which every replaced receipt leaves its id before any replacement takes one. No deposit that is still
on the chain is debited or closed out for holding an id that another deposit now has, and the engine
refuses any credit or move that would land on an id a live receipt holds, or above the finalised
frontier on an id that the frontier counts, which belongs to a deposit at or below it. Each moved
deposit's cash nets out, and a Critical alert is still raised for each replaced receipt. The trading
server sequences none of a reorganisation's changes until each orphaned deposit is either paired with
its replacement or, once the scan reaches the eligible head, known to have been dropped.

The chain can drop a deposit at the eligible head and include the same transaction again a few
blocks later. In that case the reversal may have left the client's account below zero, and the house
may have written that shortfall off, at once or after a market that could not trade reopened. The
engine keeps each dropped deposit against its account and records every later write-off against that
account. When the same deposit, with the same beneficiary and amount, is credited again, the engine
repays the house, from its principal, the write-offs recorded since it was dropped that no other
returning deposit has repaid. The client keeps no loss that the house absorbed while the deposit was
missing, pays nothing for a write-off from before it was dropped, and repays each write-off once.

A reversal opens a signing hold, under which no state root is signed until the next finalised custody
frontier. The trading server sequences that frontier only after every change of the scan, so the
deposits in a signed root always match the chain at that frontier. Any intermediate state between a
reorganisation's first change and the next frontier is never committed to a signed root.

Known limits:

- The quorum's guarantee assumes that an honest majority of providers serves the intended chain and
  token, which endpoint independence alone cannot establish. A compromised majority is trusted, and
  the independence of the providers' operators cannot be verified by machine.
- The vault, its token, the provider endpoints and the finality tag come from the host-supplied
  configuration. Only a verifier holding a published copy of that configuration can check it against
  the attested configuration hash.
- Reversals before finality, and the handling of a missing quorum, are in scope.
- In a log from before deposit finality, a host cursor decides which blocks are scanned, and
  advancing it can skip deposits. Checkpoint reconciliation detects the resulting mismatch in the
  deposit count, and escalates after its configured catch-up deadline.
- When such a log activates deposit finality, its EVM credits gain no finality from their old tag,
  their credit status, the host cursor or a change of configuration. Activation records their
  verified credit ledger and locks unresolved principal without crediting cash again. An exact proof
  of the canonical receipt, or withdrawal finality, releases each lock independently.
- Missing or ambiguous historical identity keeps that principal locked, with a Critical alert, and
  an adopted receipt takes the normal reversal path. Before it opens the log for writing, recovery
  refuses to sign a stranded legacy approval that consumes unresolved principal until an independent
  proof of finality succeeds.
- Inherited unsigned approvals keep their authenticated approval prefix across activation, and later
  funding needs checkpoint coverage of its own sequence before its signature is released. A proof of
  finality authorizes only the inherited obligations it proves safe, and never applies cash again.

## Withdrawals and the exit

A checkpoint is signed as `engine.checkpoint.v3`, with both halves of the hybrid signature. It signs the
vault, the sequence number, the state root and the parent's sequence number and root, and with them:

- the cumulative command prefix after its last command and a root over the prefix points through its
  interval, which commit it to the log that produced its root;
- the stamp, in milliseconds, of its last command;
- a digest of the input counters its state consumed, zero while the engine counts none;
- the vault signer epoch it was signed under;
- the assignment it was signed under: the taken turn and its position while that turn is the one in
  effect, with the release and generation the enclave's keys are sealed in, as a log head binds them, and
  zeros otherwise. A replay checks the turn and position; the release and generation are the schedule's
  to hold;
- the command seal chain's link at its last command.

The vault's checkpoint store refuses a checkpoint whose stamp is more than its tolerance, 15 minutes at
launch, from the block's time, earlier or later, so a checkpoint cannot claim a time the chain contradicts.
It also refuses a stamp earlier than its parent's and an epoch that is not the vault's current one. The
bound applies to the last command's stamp only. The stamps of earlier commands are known only to be no
later than it. A checkpoint the vault refuses for good, because the finalized block's time is past its
stamp by more than the tolerance or its epoch has passed, is superseded: the trading server records
that durably before anything else, drops it and every checkpoint signed past it, and raises the Warning
`checkpoint_superseded`. Its next checkpoint is signed over the same parent, and a restart never posts the
superseded one again. A checkpoint is superseded only once the refusing block is finalized, so it
lands a finality delay after the stamp bound passes.

`engine replay` checks each such checkpoint's prefix, points root, stamp, inputs digest, seal link, epoch
and assignment against its replay, and with `--custody-config` also against the store's stored fields.

The vault pays a withdrawal only when all of these hold:

- the current signer authorized it, in the current signer epoch;
- its account nonce has not been used;
- it is presented within 24 hours of signing;
- a proof shows that its approval is included in an accepted root;
- that root's checkpoint is past its challenge window, and, while the checkpoint is younger than a day, the
  payment fits the cap, as [the challenge window and the cap](#the-challenge-window-and-the-cap) describes.

A withdrawal signature never settles its approval. Finalized evidence that the custody nonce was
used settles it, and replay clears an approval on that evidence only with an independently trusted
signer and deployment.

An expired authorization is replaced only on its account's signed request, which access screening
checks like a new withdrawal. It is never replaced by a signer rotation, on a schedule or on
restart. A rotation replaces only an authorization that is still usable, and the vault rejects
retired epochs at once. The history of accepted checkpoints authenticates historical roots, and the
immutable history of signer epochs independently authenticates reissues against older roots during
recovery and replay against custody. The tail of checkpoints that the vault has not yet anchored
still requires the current signer.

Startup and the release of signed withdrawals use custody's withdrawal finality tag, independently
of the credit tag and its confirmation depth. Inclusion in the latest block alone never authorizes a
release. New withdrawals pause while the latest finalized checkpoint's custody prefix is unproven
against canonical receipts, and resume once a checkpoint with proven coverage reconciles. A failed
chain read never lifts a pause or erases a proved divergence. A trading server with real attestation
and EVM custody requires `[checkpoints]`, which provides this protection.

Once the latest checkpoint past its challenge window was posted an exit period ago, which is 14 days at
launch, anyone can start the permanent exit against that checkpoint's root. A checkpoint still inside its
window neither becomes the exit's root nor holds the exit off. The exit ends signed withdrawals, checkpoints,
deposits and distribution claims, and registers claims proven against that root during the claim window. It adds
a deposit's unfinalised principal to a claim only where the vault's own record of the deposit
matches the credit that the root commits for it, with the same payer, amount and beneficiary. The
exit refunds to its payer each deposit that the root holds as pending, or does not hold. It also
refunds the deposit at any id whose credited, pending or held receipt in the root does not match the
vault's record, so a receipt that a reorganisation removed is not paid from other clients' funds.

Known limits:

- While a daily turn is in effect whose set names two or more members, the enclave also signs a
  withdrawal only once a check by another member covers its approval, as
  [the log check before withdrawals](#the-log-check-before-withdrawals) describes.
- Every USDC payout the vault makes depends on USDC's issuer: withdrawals, distribution claims, exit
  claims, deposit refunds and the release of the house remainder. Each reverts unless the vault's
  balance falls, and the recipient's rises, by exactly the amount sent. The token address is
  immutable. If the issuer adds a transfer fee, pauses the token or blocks the vault's address, every
  payout reverts, the exit's included. Neither the operator nor the timelock can work around it, as
  the token cannot be changed once the vault is deployed. The exact-transfer check is deliberate: it
  stops a fee from being paid out of other clients' funds.

## The challenge window and the cap

A watcher that finds a false checkpoint has time to have it stopped before anything it proves is paid. A
withdrawal, a distribution claim or a MONKEY claim proven against a checkpoint pays only once the checkpoint's
challenge window, counted from the block time it was posted at, has passed: 60 minutes at launch. Before that the
vault refuses it with `ChallengeWindowOpen`, naming when the window ends, and the claim root `MonkeyMinter` reads
refuses the same way.

Withdrawals and distribution claims against checkpoints younger than a day count against one cap, a tenth of the
vault's USDC per rolling 24 hours at launch. The 24 hours are kept in hourly buckets, this hour's and the 24 before
it, so a payment counts for at least 24 hours and leaves the cap as the 25th hour after the hour it was made in
begins. The cap is a share of what the vault would hold had nothing been paid
against young checkpoints in those 24 hours: its USDC now plus those payments. That is its USDC at the period's start,
but for what deposits brought in since, which raise the cap, and what payments against older checkpoints took out,
which lower it. A payment past the cap reverts with `YoungCheckpointCapReached`, naming the time its checkpoint is a
day old; from then nothing caps what the checkpoint proves. A payment the vault's USDC cannot cover fails at its
transfer whatever the cap. The window, the cap's share and the day are constructor values the checkpoint store holds
to bounds, a window of a second to 12 hours, a share of one basis point to the whole and a day longer than the window
and at most 7 days, and nothing changes them after deployment.

The exit takes the latest checkpoint whose window has passed, and its period counts from that checkpoint's posting, so
a root nobody could still challenge is never the exit's.

The trading server signs each authorization once its checkpoint is final, and its payouts read names, for
each authorization, when its checkpoint's window ends and when the checkpoint is a day old.

Known limits:

- The window adds its length to every withdrawal and claim. While a daily turn of two or more members is in effect, it
  adds to the wait for [the log check](#the-log-check-before-withdrawals).
- A large honest withdrawal can wait a day, and a little more across a restart. Anyone with capital can fill the cap
  with withdrawals of their own against young checkpoints, and every other payment against a young checkpoint then
  waits until its checkpoint is a day old. An authorization lasts 24 hours from its signing, which follows its
  checkpoint's finality by minutes, so a payment past the cap has only those minutes between its checkpoint becoming a
  day old and its authorization's expiry. Once it expires, its account asks for it to be signed again, and the new
  authorization proves against the same checkpoint, by then not capped. That holds after a restart or a daily
  turn's handover too, as the server rebuilds the proof from the authorization it logged. If a logged proof does not
  verify, the approval is proved again at the checkpoint the server holds when it restarts, which may be inside its
  window or young again, the Warning `payout_proof_unusable` is raised and the payout reads `reproved`. With a day of at most 24 hours, the reissue's own 24 hours outlast that
  checkpoint's day, as the checkpoint was posted before the reissue was signed, unless block time runs ahead of the
  trading server's, which the store allows by up to its stamp tolerance; an authorization whose `expires_at` falls
  before its `uncapped_from` is signed again once it expires, and then pays. A distribution claim past the cap pays at its refusal's `uncappedFrom` with
  the proof it was refused with; the trading server serves a proof at the vault's newest checkpoint only, which a
  later ask finds younger.
- The window protects only if a watcher's proof or challenge is included within it. Arbitrum's sequencer can leave a
  watcher's transaction out, and forced inclusion through Ethereum takes about a day, longer than the window, so a
  sequencer that censors watchers defeats the window. The sequencer also sets the block times the window and the day
  are measured in, up to an hour ahead of Ethereum's and a day behind it, so a sequencer working with whoever posts a
  false checkpoint can end the window before a watcher could act, with nobody censored. Censoring watchers for the
  day forced inclusion takes, or holding block time back and then moving it forward, ends the cap's day the same
  way, after which the checkpoint pays uncapped; a longer day at deployment raises what that takes.
- The cap bounds only what leaves before a checkpoint is a day old. A false checkpoint that survives its window and
  every challenge pays everything it proves once it is a day old. The cap counts neither MONKEY minting, which the
  minter bounds by the emissions released, nor the exit's payouts, which ignore withdrawal pauses by design.
- A proof that one epoch's signing key signed two conflicting artefacts strikes that epoch's
  checkpoints that are still inside their window, with every checkpoint posted after them. When the
  strike retires the current signing key, it also pauses withdrawals, distribution claims and claim
  roots, as [Fault proofs](#fault-proofs) describes.
- No contract holds a checkpoint's payments by itself when its state root disagrees with a replay of
  the true log. No two signed artefacts contradict such a root, so no fault proof can strike it.
- Within the window, only the guardian stops a checkpoint with a false state root from paying, by
  its pause or by retiring the signing key. The guardian's pause stops withdrawals and distribution
  claims only.
- `MonkeyMinter` reads `claimRoot`, which the guardian's pause leaves open. Only retiring the
  signing key also stops MONKEY claims against a checkpoint with a false state root.
- No contract places a dispute's hold on a checkpoint today. A hold that ends in the checkpoint's
  favour before the checkpoint is a day old would leave its payments capped for the rest of that
  day. A hold that ends later would release everything the checkpoint proves at once.
- The holding cost of the [challenge bonds](#challenge-bonds) assumes a dispute ends within about a
  day. A dispute can end 21.5 to 23.5 hours after its checkpoint is posted. With a checkpoint young
  for 24 hours, that leaves half an hour to two and a half hours of capped payments.
- The time a checkpoint stays young may be set at deployment to up to 7 days, to outlast a longer
  dispute.

## Replay disputes

A replay dispute settles a checkpoint whose root the published commands do not produce. The two
sides narrow their disagreement to one command, and then to one step inside that command. A
zero-knowledge proof then decides that step. This section describes what a step needs from the
state, and why a step proven from part of the state reaches the same result as the whole state.

Each command runs as a fixed sequence of steps. A step starts from a claim and ends at the next
claim. A claim is a state root together with a hash of everything else that the command has kept
so far. A proof of one step cannot carry the whole state, so it carries a witness instead. The
witness is the part of the state that the step reads, together with a proof of each part against
the claim's root.

The state is held in a tree. Each leaf of the tree holds one entry of the state, such as an
account, a position or a market. The state root is a single hash of every leaf. A proof that a leaf
is in the tree, or that no leaf sits at a key, is therefore checked against the root alone.

### What a witness gives

Once the dispute has narrowed to one step, each side posts a list of the account addresses that
the step reads. A list also names any other key that the step reads at the head of a queue, such
as the next withdrawal request. The witness gives the state of the union of the two lists. A side
whose list is true needs nothing from the other side, because adding genuine addresses to a list
does not change the step's result. The side whose claim matches the step's result wins.

For each address in the union, the witness gives the following:

- The address itself, its owner if it is a sub-account, and every sub-account of that owner. An
  account's volume tier and toxicity add-on are its owner's, so leaving out one member of a family
  would change what the others pay.
- Every leaf keyed by the address, each given or proven absent. These leaves hold the account, its
  request nonce, its emission and distribution entries, its stake and its session keys. They also
  hold its toxicity score, volume book, eligibility, reversed deposits, sub-account link, senior
  notes and counts.
- Every position of the account, with the position's opening time and its take-profit and
  stop-loss levels. The account leaf counts the positions.
- Every resting order, pending markout and bet holding of the account. A pending markout is a fill
  that waits to be measured against the index for the toxicity score. A leaf of its own, keyed by
  the address, counts the three, and the witness must give as many of each as that leaf counts.

The witness also gives every listed market's leaf and the history that sets its markout spread,
because every step reads them. It also gives the leaf of the remaining state, which holds the state
that no other leaf holds. That leaf names every listed market and holds the size of each set that a
step counts or tests for emptiness.

Some records of the operators, the votes and the binary markets have leaves of their own. These
are the waiting elections, rotation sets, turn assignments, refused turns, penalised members, time
in office, frozen binary models, binary launch terms, market bounds and pending governance changes.
The witness gives every one of these records, and the remaining-state leaf holds how many there
are, so a witness that leaves one out does not match the root.

A step refuses two records under one key. One leaf would stand for both, so a copy could take the
place of a record that the witness left out.

Each market's leaf counts the accounts that hold a position in the market. For a binary strike, it
counts the accounts that hold the strike's contracts. A step that holds only some members of a set
reads the set's size from one of these leaves.

Every pending corporate action is in every witness. Each holder that an action captures has a leaf
of its own, and the action's leaf counts them. A dividend pays its holders one at a time, and a
step that removes an action takes its holders one at a time. The witness gives the holder that
each step reads.

An action is removed once it applies. A dividend that fails is also removed. A split that fails
stays pending, and its holders keep their leaves. A step that reads all of an action's holders at
once refuses a witness that gives fewer than the action's leaf counts.

A witness may leave out two kinds of entry that a step does not read. The first is a market's
trailing-stop peaks. A trailing stop follows the best price that the market has reached since the
stop was set. The peaks hold those prices for the market's stops. The market's leaf still counts the
stops that the peaks cover.

The second is the pending markouts of accounts that no list names. If a step reads an entry that the
witness left out, the step ends without a result.

The witness proves each part against the claim's root with the part of the state tree on the
paths to its keys. A subtree off those paths that holds two or more leaves is given by its two
children's hashes. A subtree that holds a single leaf is given as that leaf. A leaf hashes
differently from a branch, so a witness cannot pass off a leaf as a whole subtree. Removing a
neighbouring leaf moves the remaining leaf up exactly as the whole tree would.

Every entry that a witness gives must be bound by a leaf in the root. A position and a bet holding
share one kind of leaf, and the account leaf counts them together. A step therefore refuses a
position at a binary market or at the senior notes' market, and a bet at any other market.

A step also refuses levels or an opening time for a market in which the account holds no position.
It refuses levels in a form whose leaf would leave a field out or would hash the same as another
form, such as a trailing stop marked as guaranteed. It also refuses two entries that would write the
same leaf. Waiting elections must be in the order of their epochs, because their leaves do not
record their order.

### How each kind of leaf is read

Every kind of leaf is classed by how commands read it. The step checks each read it makes against
the classes of the kind of leaf it reads. One test runs every reference log and every mass event,
and it fails on any read that no class allows. A second test fails on any kind of leaf that has no
class. A walk visits the members of a set one at a time, in the order of their keys, from a cursor
that the claim commits.

One check reads without this record. An order of several legs checks the pending markouts that its
legs matched. These are its account's own, and the witness gives all of them once the step reads
the account.

| Class | What the step requires | Kinds of leaf |
|---|---|---|
| Given whole | the leaf, or every member of the set | the remaining state, the exit terms, pending corporate actions, the operator, vote and binary records in leaves of their own |
| Keyed by an address | every leaf of each listed address and its family, given or proven absent | accounts and every entry keyed by an account |
| Keyed by a market | every listed market's leaves | markets, markout spreads |
| Looked up by key | each key the step reads, proven present or absent | credited and staking references, receipts and their transactions, legacy principal, approvals, corporate references, a market's trailing-stop peaks, a corporate action's captured holders as a capture writes them and a payment or removal takes them |
| Given whole by group | every member of each group the step reads, as many as the group's own leaf counts | a corporate action's captured holders, if a step reads them all at once |
| Walked | each member the step reads is one a list names | accounts, period results, stakes, note holdings, resting orders and holders per market, holders per strike, the withdrawal queue's head, a corporate action's captured holders |
| Contiguous queue | the entries read at the queue's ends or by position | pending markouts, queued note redemptions, awards |
| Emptiness by a committed count | the set's size, from the remaining-state leaf or a market's leaf | every set a step counts or tests for emptiness |
| Scan | every member | receipts and staking references, as the custody activations scan them |

### Why a superset gives the same result

A step proven from the union of the lists is correct when every genuine superset of what the step
reads gives the same result. Each such superset must include every member of each family it
touches. The argument differs by the kind of step.

- **Reading the command, streaming its events and halting.** These steps read no state but what the
  check of the claim's continuation reads, which the honest list names.
- **A command's own work, run as one step.** This covers placing or cancelling an order, an operator
  instruction and every other command that changes no custody state, apart from the walks that the
  bullets below describe. It also covers the parts of every command that still run as one step.
  These are the session refresh and the rollovers of the oldest logs, from before corporate actions.

  The step selects the accounts it acts on from indexes that it rebuilds from the accounts the
  witness gives. For example, it selects the resting orders that a price triggers, the levels that
  the price fires and the accounts below their close-out level. Each of these tests depends only on
  the account's own entries, its family's entries and the market's state.

  An account that the honest list leaves out is therefore one that the test does not select, and
  adding it to the witness leaves it unselected. The honest list names every account that the step
  reads by address, and every member of each set that the step reads whole.

  A few of these steps also test an index for emptiness or size without acting on its members.
  Whether a market holds positions decides how an operator may change the market's price rules,
  benchmark, calendar, futures contracts or quote currency. That test reads the count in the
  market's leaf.

  Whether a market holds any take-profit or stop-loss levels decides whether a price first brings
  the market's stress level up to date. That test reads the account of the market's first holder of
  levels. The honest list therefore names a holder, and the index that the union rebuilds holds at
  least one.
- **Prices, fills and close-outs.** A price walks the guaranteed stops, resting orders and
  take-profit and stop-loss levels that it reaches, and then the accounts below their close-out
  level, one member a step. Each walk takes the next member after a place that the claim commits,
  from an index that the step rebuilds from the accounts the witness gives.

  Whether an account is a member depends only on its own entries, its family's entries and the
  market's state, so the argument for closing a staking period applies. A close-out check visits
  every holder of the market and tests one account a step. Its order therefore does not depend on
  the index of close-out levels that the live path keeps.

  Within one account's close-out, each step closes one position or offset group, or sells back one
  bet, and reads no other account. A fill that matches earlier fills of its account for the
  toxicity score takes one of the account's pending markouts a step, and the witness gives all of
  them. An order of several legs keeps what its legs change in the claim until every leg has filled,
  and then writes those changes to the state one part a step.
- **The corporate timeline and the rollovers.** The timeline looks for the next date on which a
  corporate action or a rollover falls due. Each of its steps reads the next pending action, in the
  order of their identifiers, and the first action that it has found due, to check that date.
  Every pending action is in every witness, so the next action is the same. At that date, each step
  takes one action that falls due there.

  A capture records one holder's quantity a step. It takes the holders from an index that the step
  rebuilds from the accounts the witness gives, as a close-out check does. It reads how many holders
  the market has from the market's leaf.

  A dividend checks every holder's payment and the running total, one holder a step, before it pays
  anyone. It then pays one holder a step. A split checks every holder, every owner of a resting
  order and every pending markout, one a step, before it changes anything. It then scales them one a
  step. It reads each markout's account by address, so the witness gives the markout.

  A dividend's checks take the next holder after a place that the claim commits. Its payments, and
  the removal of an action's holders, take the first holder left, because each holder is removed as
  it is taken. The honest list names that holder. Every holder that the witness gives is proven
  present, so the union yields the same one. When no holder is left, the honest list names none, and
  no genuine holder remains.

  The close-outs at the start of a weekend gap test one account a step, as a close-out check does.
  A rollover charges one account a step, and the claim keeps the root of its charges so far as the
  edge of a tree that each charge extends.
- **The checks after fills and the markout pass.** The claim holds the accounts that a command's
  fills touched, and each step checks one of them, read by address. The markout pass takes one
  markout a step from the head of the queue, and returns those that must still wait one a step. The
  queue runs without a gap, so the step reads it at its ends or by position and needs no list.
- **The emission close's weighing pass.** Each step weighs one account, the one with the least
  address that still has a period result. The honest list names that account, and the witness
  proves that no listed address below it has a period result. The union therefore yields the same
  account, and the number of accounts left comes from the committed size.
- **The emission close's allocation pass.** Each step takes one account, at its place in the list
  of weights that the claim commits, and reads it by address. No other account is read.
- **The stress refresh.** Each step refreshes one market. Every market is in every witness, so the
  next market is the same.
- **Withdrawal approvals.** Each step takes the request at the head of the withdrawal queue. The
  honest list names that request's key, and the witness proves that no listed key below it exists,
  so the union yields the same request. The step reads the request's account by address.
- **Note payments.** Each step takes the redemption at the head of the senior notes' queue. The
  queue runs without a gap up to the ticket before the next one, and the remaining-state leaf
  commits its size. The step therefore reads the head by its ticket and needs no list. It reads the
  holder's account by address.
- **Closing a staking period and accruing the senior notes' coupon.** Each of these walks takes the
  next account after a cursor that the claim commits. The step reads that account by address. The
  honest list names it.

  Closing a staking period first walks every account. That walk adds up what the house would bear if
  every deposit that is not yet final were reversed. The period distributes none of that amount.
  Closing the period then walks the stakers.

  Accruing the coupon walks the holders of senior notes. It runs when a staking period ends, and
  before a vote's change of the notes' terms takes effect.

  Every member that the witness gives is proven present, so none of them lies between the cursor and
  the true next member. The union therefore yields the same member. When no member is left, no
  genuine member lies after the cursor. The totals that a walk adds up are part of the claim.

  Closing a staking period pays the awards before the stakers. Each step reads one award by its id.
  The award ids run from 0 without a gap. The remaining-state leaf commits how many awards there
  are. The step therefore needs no list of award ids.

  The step reads the award's recipient by address, so the honest list names the recipient.
- **Approving an award.** Each award names a published security advisory by its identifier. An
  advisory can be awarded only once. A vote that approves an award first compares its advisory with
  the advisory of each earlier award. Each step compares one earlier award, which it reads by its
  id. A match refuses the approval. As when a staking period closes, the committed count of awards
  means that the step needs no list of award ids.
- **Binary settlement.** Each step pays the next holder of a strike after a cursor that the claim
  commits, from an index that the step rebuilds from the accounts the witness gives. The argument
  for closing a staking period therefore applies.

  The step reports how many holders of the strike it leaves unpaid, and keeps the strike listed
  until none is left, from the count in the market's leaf. Later steps settle the debts of the
  holders paid, from a list that the claim commits.

  A holder that owes and holds no position then has its other bets sold back, one bet a step. Each
  bet is the holder's own entry, which the witness gives in full. A last step writes off what the
  holder still owes once it holds no bet.

  A bet that cannot be sold, such as one past its cut-off, waits for its strike to settle. Its
  payout, if any, pays the debt first.
- **Splitting corporate snapshots.** An activation can find holders captured into an action's own
  leaf. It moves each holder into a leaf of its own, one holder a step. It takes the actions in the
  order of their ids, and each action's holders in the order of their addresses. The action's leaf
  holds the holders still to move. Every witness gives every pending action. A step therefore reads
  nothing that a list must name.

Tests check the property by running steps from witnesses beside the whole engine. Each step must
reach the claim that the whole state reaches. The tests run every unit of the latest reference log
and every unit of each mass event's own commands on a small book. They also run an operator's change
to a market whose holders no list names.

Further tests pad the lists with genuine accounts below and above the true members, with addresses
that hold no account, and with whole families. Others forge one part of an honest witness at a
time, such as a leaf, a balance, a committed size or an unbound entry. The step must refuse each
forgery with the error that names it.

### Known limits

- No dispute contract or prover runs this step yet. This section describes the step that a dispute
  will prove, and the checks that the engine's code makes today.
- The superset property is a property of the engine's code, not of the root. The tests above check
  it for every kind of step, but they cannot cover every state.
- A step that changes custody state is refused. The exit terms at every root are computed from every
  receipt above the finalised frontier, and a witness cannot carry all of those receipts.
- A step that runs under the rules in force before the per-account counts were added is refused,
  because the root it starts from commits no count. A dispute over a command from that part of a
  log cannot be settled from a witness.
- The activation that adds the counts writes each account's first count leaf in a step of its own,
  and a step refuses each of these. No earlier root bounds which resting orders and pending
  markouts belong to an account, so no witness can show that it gives all of them. A log that
  starts under the current rules activates them at genesis, when there is no account to count.
- An activation from an older version may first move records into leaves of their own, one record
  a step. A step refuses each of these too.
- A step that reads a trailing-stop peak or a pending markout that the witness left out ends
  without a result instead of returning an error. Either way, no proof can be made from that
  witness.

## Sub-accounts

A wallet may open up to 10 sub-accounts. A sub-account's address is
`CREATE2(factory, keccak256(abi.encode(owner, index)), init-code hash)` under the factory recorded in
the log, `SubAccountFactory`, whose clones are EIP-1167 minimal clones of one implementation. The
vault and its exit pay a sub-account as any account, at that address, whether or not anything is
deployed there. Anyone may deploy the owner's clone there through the factory, and only the factory
can create code at that address: the clone takes its owner at creation, in the same call, and nothing
changes it. Anyone may call the clone's `sweep(token)`, which pays its whole balance of the token to
the owner. Neither contract has an admin or an upgrade.

The owner's key signs every request for a sub-account, with the sub-account's address as the signed
`account`, on the sub-account's own nonce sequence, so a signature for one of the owner's accounts
never passes for another. The operator key in effect signs for no sub-account, as for no account. A
sub-account is screened and checked for a declaration as its owner. A transfer moves at most what its
source could withdraw, so unfinalised principal stays in the account it was credited to, and a
reversal's write-offs fall on that account. A sub-account cannot withdraw through the vault's
`withdraw`.

A sub-account's standing is its owner's. Each account keeps its own volume book, and the owner's tier
is the one all of its books reach together, day by day, so each of its accounts trades at that tier
with its benefits, margin floors and limits. Each account's markouts score the owner's one toxicity
score, whose add-on prices every account of the owner. Each account's realised results and write-offs
join the owner's emission period result, so the owner's one ledger takes a sub-account's write-off as
its own debt, the owner alone holds the entitlement, and its weight is forfeited for a period that
ends while any of its accounts holds negative cash. A claim mints to the owner as to any account, so
`MonkeyMinter` is unchanged. The version that moves standing to the owner joins each sub-account's
toxicity score, open period result and emission ledger to its owner's; an entitlement a sub-account
earned before it stays at the sub-account's address, whose clone sweeps the MONKEY a claim mints there
to the owner.

The node records the factory once, from its configuration, after reading through the custody quorum,
at a final block, that the factory and its implementation run the runtime code whose keccak-256 the
configuration pins, that the minimal clone of the implementation hashes to the configured init-code
hash, and that the factory derives the address the engine derives. Every start reads them again, on a
log that has recorded the factory too, and refuses to start on any that differs. The pins are the code
this tree's contracts compile to, which a release's configuration must name. No vote records the
factory, so the release's configuration alone names it. The node records it only once the version that moves standing
to the owner is in force, so no log opens a sub-account with a standing of its own.

Known limits:

- One sub-account can go bust while another of the same owner profits, and the house takes the
  shortfall, as with two wallets. A report of this alone is not a new finding.
- The node's check binds the code the factory and its implementation run to the release's pins, at the
  final block its start reads. Neither contract can change its code, having no upgrade or
  self-destruct, so the read holds for the factory's life.
- Each sub-account keeps its own request rate, resting-order limit and session-key introduction
  budget, so one wallet with ten sub-accounts has eleven of each. Its screening takes its owner's
  share of the API's screening capacity.
- Ether sent to a sub-account's address stays there, and a token the owner cannot receive stays in
  the clone.
- A round trip is matched within one account, as its positions are its own: opposite fills at one
  index in two of an owner's accounts each count toward its volume and each score its toxicity. In
  the score their markouts cancel while their weights add, as do those of any fills without edge,
  such as one account's own buys and sells as the index moves, at the same spread a fill. A report
  of this alone is not a new finding.

## The vault's governance

The deployment's multisig proposes changes through a timelock with a nonzero delay, which is three
days at launch. The timelock lifts a withdrawal pause, changes the deposit pause, and names the
release that may hold the enclave's keys. While the registry's `rotationEnabled()` is false, the
timelock sets one launch measurement and configuration hash as the current release. Nothing else
changes that release then. `rotationEnabled()` is false while rotation's switch is off and no drawn
turn names the operator. Turning rotation off leaves the vault naming the release its keys are on.
Once an installation ends the drawn turns, the vault names no release until the timelock names one.
While rotation is on, the timelock approves releases for the operator in effect, whose candidate
account moves the vault's current release to one of them, withdrawing the approval of the release it
leaves. A release belongs to the first candidate that the timelock approves it for or installs on
it. The deployment's release belongs to the deployment's operator. The registry refuses a release
for any candidate but its own.

The timelock installs the vault's signer, a pair of the enclave's address and its ML-DSA-65 key's id.
While rotation is on, it can install only the enclave address that the operator in effect registered.
The vault also moves its signer, with no timelock, to a member's vouched standby key pair when the schedule
promotes that member, as [liveness and promotion](#liveness-and-promotion) describes: the key's address and
the id of its ML-DSA-65 key, which the schedule recorded when it registered the key. The timelock
alone points the vault at another `PqVerifier`, the contract that checks the ML-DSA half of its
signer's signatures.

The timelock also names the vault that `MonkeyMinter` mints against, which must be a vault under the
same timelock, and the vault and the schedule that the registry follows. It moves the minter to
another vault only once the guardian has retired the current vault's signer, so that vault's roots
claim nothing more. It changes the registry's vault and schedule, which must be built for the
registry over log heads that follow that vault, only while rotation is off and no drawn turn runs,
of the schedule it follows or of the one it names, which drew while the registry named it before, and, but to name a first schedule for the vault the registry follows, only once the guardian
has retired that vault's signer. A vault reads its registry's schedule, so after either change it reads
one that drew none of its turns, and names the release it held before its own turns again. The vault promotes a signer, and hands out a turn's
generation, only for the schedule the registry names, so a schedule the registry has left cannot act
on the vault it follows, and draws no turn and witnesses no slot. Log heads follow one vault for good, so those of a vault whose signer is
retired take no head.

The vault's guardian is fixed at deployment, and the deployment sets it to the same multisig, which
acts as guardian without the delay. The guardian may pause withdrawals and USDC distribution claims
for seven days, and it cannot extend that pause. It may also retire the signer. After a retirement,
the vault refuses withdrawals, checkpoints and promotions until the timelock installs a signer. Its
roots prove no MONKEY or USDC claim until that signer posts a checkpoint, which an exit that starts
first rules out.

The vault's exit verifier checks every proof that the vault pays on. The exit verifier also values
the exit's claims. The vault creates the exit verifier in the vault's own constructor. The creation
code comes from a separate contract, the exit verifier's blueprint. The blueprint's code is a marker
byte followed by that creation code.

Before it creates the exit verifier, the vault checks the blueprint's code against a hash that the
vault's own code fixes. So the exit verifier runs the code built with the vault, starts with no
registered claims and serves only that vault. Nothing changes the exit verifier after deployment.

Known limits:

- The vault trusts the timelock's choice of signer. While rotation is off, the timelock can install
  any signer. While rotation is on, it can install the enclave address that the operator in effect
  registered, which the chain does not check against an attestation, with any ML-DSA key id: the
  registry names no enclave's ML-DSA key.
- The vault trusts the timelock's choice of `PqVerifier`. One that accepts every ML-DSA signature
  leaves the ECDSA check alone in force, as before the vault took the pair. The choice also decides the
  key store that standby registrations store their blobs in and that verifies a promoted pair: a pair
  whose blob the store in use lacks verifies nothing, so its epoch's checkpoints, withdrawals and binding
  heads fail, until anyone deploys the key there from its registration's event. The repoint procedure
  deploys every standby record's key into the replacement's store, before the repoint and after it.
- The on-chain ML-DSA-65 verifier is ZKNox's, from a branch of theirs with no audit that its authors no
  longer develop, vendored unchanged and maintained as this project's own. Its agreement with three Rust
  implementations on every published and generated vector is its regression suite. Because the vault
  requires the ECDSA signature too, a flaw that accepted a forged ML-DSA signature would leave the ECDSA
  check, and one that refused valid signatures would stop checkpoints and withdrawals until the timelock
  repointed the vault, within the exit period.
- The trading server learns of a pause or a retirement from finalized evidence. For up to one
  finality delay after either, it can still sign authorizations, which the vault refuses.
- The minter trusts the timelock's choice of vault. Once the guardian has retired the current
  vault's signer, the timelock can point the minter at a contract that answers forged roots, and mint
  the MONKEY that the emission schedule has released and no claim has minted. While rotation is off, its `setSigner` already lets it install a key that signs
  such a root on the vault itself, and turning rotation off takes the timelock's delay.
- The registry trusts the timelock's choice of vault and schedule. While rotation is off and no drawn
  turn runs, the timelock can pair the vault with a schedule that promotes any key, which `setSigner`
  under the same condition already allows. A vault the registry has left, or whose schedule it has
  changed, names the release it held before its turns, in that release's generation, so a sealed copy
  of its keys from then opens again; its signer is retired by then, so no key it opens signs for that
  vault.
- The registry cannot move off a vault that does not answer `checkpointSigner()`, so it refuses to
  name one. It cannot tell a vault from another contract that answers it.

## MONKEY staking and distributions

`MonkeyMinter` mints each account its MONKEY emissions, and the vault pays each staker its USDC
distributions, against entitlements proven against the root of any recorded checkpoint of the
signer epoch in force, less what the account has already claimed. The minter proves against the
roots of the vault it follows, and counts what it has minted each account across every vault it has
followed, so an entitlement a later vault's log carries mints only what was not minted before. It
never mints more in total than the emission schedule has released by the block's time: the budget
of each period that has ended, the most the engine can have allocated by then, from the start and
the period budget it was deployed with. The trading server reads that budget and start through the
custody quorum at a final block, and refuses an emission schedule with another budget or start
before it sequences one, and a log or carried genesis that records one before it writes anything.
A false root that passes every check can therefore redirect only MONKEY that is released and not
yet claimed, and cannot mint stake ahead of the schedule. The staking contract
holds staked MONKEY, enforces the unstake cooldown, and emits the events that the engine mirrors from
finalised blocks. The trading server
mirrors only the staking contract that the configured registry records as the one it deployed, and
checks `InitStaking`'s epoch and cooldown against that contract alone, so a configuration cannot name
a contract that merely answers as the registry's own. The staking mirror's references to those
events, and the anchors that record how far it has scanned, are part of the state root. The
mirror's frontier is the latest finalised block it has mirrored. A distribution epoch closes only
once that frontier has passed the epoch's end, so no epoch's close pays a stake set that the mirror
has not brought up to the epoch's end.

The mirror reads a window of finalised blocks in one log read over its range. A strict majority of
the custody providers must agree on it together with their header at the window's end. A window that
ends at the block the release tag names must end on the hash the quorum voted with the tag. One that
ends below it, in a catch-up, is read with each provider's header at the release tag's block in the same
voted answer, which must hold the tag's hash, so either way the window is bound to the release tag's
chain. The frontier the mirror records is read again each poll. The headers from the lowest block an
event is in up to the window's end are read through the quorum and must each name the one below as its
parent, ending on the window's end, and each event must be on its block there. Every event block is
therefore on the release tag's chain, whatever backends answered. Each such block is also read again by
its hash, and the mirror stops if those reads disagree with the range read. A provider whose log backend
holds another fork therefore cannot add an event. A log backend that lags cannot drop one from a block
where it returns another.

Epochs close in turn. When the mirror falls behind and then catches up, each epoch whose end it has
passed closes in order, at the stake set the mirror held when it passed that end, and no epoch is
skipped. A holder that stakes after the mirror's first completed scan past an epoch's end is
therefore paid nothing for that epoch. The
operator's share of an epoch is split among operators by their sequenced time in office up to the
epoch's end, however late the close runs, and the next epoch counts time in office from that end.
An operator that holds back the mirror therefore gains no share by doing so.

The staking contract and the operator registry count and hash the events the engine mirrors from them,
`Staked`, `UnstakeCompleted` and `Slashed`, and `RotationChanged`, `Elected` and `OperatorInstalled`. Each keeps
the count, a running keccak-256 hash over a record of each event and each event's block time
(`InputRecords`), so a checkpoint's claim about which of them its state consumed can be checked against the
contract's own storage. A record is the event's topic0, its block number and timestamp, and its fields. The block
number is Arbitrum's own, the one the logs carry, and the engine shares the encoding and its vectors. The staking
contract also records each account's stake, pending unstake and self-bond, and the totals, at every change,
keyed by block. A read gives the value at the end of a block before the current one, so a vote that reads the block
before it opens counts nothing staked in the block it opens in.

Only a dispute contract of the vault the operator registry follows takes stake. The staking contract asks that
vault `isDisputeContract`, and any failure, a vault without that view among them, is a refusal. Slashing power
therefore follows the registry's custody, and the alpha's vault, which names no dispute contract, slashes nothing.
A dispute contract reserves stake and pending unstake that no other reservation holds, slashes only what it
reserved, pending unstake first, and releases the rest. An unstake completes only past its account's reservations.
From `V110`, with the launch vault's dispute contracts, a proven fault slashes the member's self-bond from its bonded
stake whatever any vote reserved, and the reservations shrink to what is left. Until then nothing calls it: the
alpha's vault names no dispute contract. The registry qualifies a candidate by the self-bond the staking contract locks
now, so a member slashed below the minimum self-bond stops qualifying. Each slash pays the MONKEY to the recipient
the dispute contract names and emits `Slashed`. From `V110` the engine mirrors it as it mirrors a completed
unstake, so the account's stake and the total fall by the slash, and the next close distributes on what is left.

Bug bounty awards are paid from the same distributions. Only a passed vote of the rotation set
approves an award. The engine refuses the command that approves one, or that moves the awards' cap,
when the operator signs it or the trading server sends it, in every state, and the fast path refuses
both. An award's amount must be the scale's amount for its severity: 250,000 USDC for Critical,
50,000 for High, 10,000 for Medium and 1,000 for Low. Each close that distributes pays the queue of
awards first, oldest first, up to the lesser of 5% of its distributable excess and 50,000 USDC. A
vote may move that cap to between 5% and 20% and between 50,000 and 250,000 USDC. An award that a
close does not finish stays at the front of the queue. An advisory is awarded once. The engine keeps
each awarded advisory identifier in its state, and refuses a second award that names one, in any
letter case, when its vote applies. The operator's fifth and the stakers' shares come from what the
awards leave, so the stakers and the operator keep at least 80% of every close. Each payment is
added to the recipient's cumulative distribution, which the vault pays as it pays a staker's. In the
vault's exit, the part of an award already credited ranks with the stakers' distributions, and the
part still in the queue when the exit starts is lost.

Known limits:

- The staking contract keeps each staker's delegations as amounts, to at most 128 candidates, more than the
  registry lists. An unstake or a slash larger than the staker's undelegated stake reduces every delegation in one
  transaction; the bound keeps that to about 3.4 million gas at most, when it empties every delegation, under a fifth
  of Arbitrum One's block gas limit, so no staker can make its stake too costly to slash.
- After a move to another vault, the old vault's dispute contracts can no longer reserve or slash, and anyone may
  release what they reserved, but a slash they had not finished is lost. A dispute open at a move slashes nothing.
- Reservations are exclusive: stake one vote reserved does not count again for another vote until it is released.
  How much of a voter's weight a vote reserves is the vote contract's rule, not the staking contract's.
- The host can delay a distribution by holding back the mirror. The excess that a delayed close
  pays is the amount the house holds above its floor when the close runs, so it includes what the
  house earned during the delay, and it is paid to the stake set of the epoch that closes. The stake
  set of a delayed close also includes the stakes that the mirror's first scan past the epoch's end
  delivered, as it does for a prompt close.
- The operator's share of each distribution is split among operators by their sequenced time in
  office. An incumbent whose host delays an elected successor's takeover therefore keeps earning the
  share through that delay.
- In a log from before staking mirror references entered the state root, recovery that can write to
  the log needs authenticated origin seals on the older staking instructions.
- The engine cannot check that an award's advisory is real and published, that its severity is
  right, or that two advisories do not describe one finding. The voters judge those, and the vote is
  only as independent as the stake behind it.
- A proposal opens only while rotation is on and a rotation set is in effect, and only a member of
  that set proposes it. It then takes votes from that set's members, at the weights the set adopted,
  until its window closes, while rotation is on, and it passes when the yes weight first passes two
  thirds. It can therefore pass after a later set with no members has taken effect, and the engine
  records the pass while rotation is on and any set, with members or none, is in effect. A vote that
  passed applies seven days after it is logged, even if rotation has turned off in the meantime, so
  an award can be approved, or the cap move, while rotation is off. The queue is paid whether or not
  rotation is on.
- An award is paid only by closes that distribute. While the house's net asset value is at or below
  the liquidity floor, or nobody is staked, the queue waits.
- The minter counts released emissions by the block's time, and the engine allocates them by its
  sequenced time. A claim of a period's allocation in a block whose time is before that period's end
  waits for a later block, which happens only while Arbitrum's block time trails the engine's
  trusted time by more than it takes to post and claim the checkpoint. While Arbitrum's sequencer
  sets block times ahead of the engine's, within the bound the chain allows it, the minter releases
  the periods that end in that lead before the engine allocates them, and a false root could mint
  them early.
- The quorum alone stands behind a window's range read for a block from which it returns no event. If
  a strict majority of providers have log backends that lag behind their own header at the window's
  end, and all return the same range without some block's every event, the mirror passes that block.
  Reading every block's header, whose logs bloom flags any mirrored event, would catch this, at one
  header read per Arbitrum block.

## Binary options

From protocol V107 the engine lists yes/no bets on BTC-USD's and ETH-USD's index in daily and weekly ladders, and
quotes and settles them itself. The operator's signed volatility level is the one input it supplies.

What the engine guarantees:

- Each ladder, its strikes, its prices, its caps and its settlement are computed from the index the price feeds
  set, the sequenced time, the protocol parameters and the level in force, in integers. A replay of the log
  reproduces every strike, fill and payout. Each settled strike logs the root over its holders' payouts, so a holder
  checks its own payout against the log with the server's proof, without the other holders' rows.
- The operator sets a level only inside the underlying's bounds, no further from the level in force when the
  minute began than a per-minute step and no further from that when the hour began than a per-hour step, with the
  steps read over any rolling minute and hour, at least 5 seconds after its last set, and a level prices only while
  it is younger than the underlying's staleness. The operator can therefore move prices
  only through the level, only that fast, and only to stop them by letting the level lapse or by not setting one.
  It has no instruction that sets a price, lists or removes a strike, moves a strike's expiry, changes a settlement, or
  touches a holding; its influence on a settlement is the host's and the noticed price-rule change the limits below state.
- The bounds, steps, spreads, floors and caps move after a notice of seven days or a vote, and a cap or ceiling
  lowered may take effect at once.
- A fill pays the quote at the sequenced time or the order's own bound, and never turns a holding across zero. Its
  cost leaves the trader's cash, so a holder cannot lose more than it paid. The house's loss on a strike and on an
  expiry is bounded by the caps, checked after every fill, a sale back included: each strike's cap counts the winning
  side's contracts less the premiums that side's holders paid, so a hedger leaving cannot raise it, and a fill passes
  unless it raises a loss measure past its cap, which keeps every holder able to leave.
- A series is quoted under the model it was listed with, so a later change of the terms moves no listed strike's
  price. A close-out sells a holder's bets back at the quote before any bad debt is written off, and a bet in its
  cut-off waits for settlement, whose payout pays the debt first. Reduce-only on an underlying stops new bets on all
  its binaries while sales back go on.
- A bet settles at the time-weighted average of the underlying's index over the last 30 minutes before expiry, each
  interval counting at the index the market held and as missing from the moment its quotes stop being fresh enough
  to price it. A window missing the index for more than a sixth of its length, or all of it, voids every strike of
  the expiry and refunds each holder what it paid. After the cut-off, 45 minutes before expiry, nothing trades, so
  the operator's level cannot move a price a trader can still deal at.
- The expiry's holders are paid by the `tick` commands from the expiry, at most 50,000 a command, so a price or an
  order sequenced while an expiry is being paid waits behind one such batch at most. A strike whose holders are not
  all paid stays listed, its market counting only the holdings left, and from the first of those ticks it is marked
  at what a yes contract pays, 1 or 0, so the house's net asset value and the exit value a holding not yet paid at its
  payout, whichever tick pays it.

Limits:

- The level is the operator's. A separate worker holding the operator key reads the volatility index of a crypto
  options venue and signs it, clamped to what a set may take now; a level set too low or too high prices bets cheaply
  or dearly until it is corrected, within its step limits, and a stale or missing level stops trading in the
  underlying's strikes. The node raises `binary_vol_stale` for it, whether or not strikes are listed. The house's loss from a mispricing is bounded by the caps, not eliminated.
- Settlement depends on the price feeds, and the host that runs the system controls when its feeds reach it. It can
  make the index missing for up to a sixth of the settlement window, which changes the average slightly, or for more
  than a sixth, which voids the expiry and refunds each holder what it paid. Nothing the operator signs after the
  cut-off changes a settlement unless a price-rule change takes effect after the cut-off, in the 15 minutes before
  the window or inside it, which changes how the window counts its intervals from then on. The operator can give
  notice of one seven days ahead, and with rotation on a passed vote can make the same change, applying seven days
  after it is logged. A change that would leave the underlying with
  no price is refused while binaries are listed on it; a host that withholds feeds can change one,
  within those two outcomes. An outage of the index
  through more than a sixth of the window voids the expiry rather than settling it, and a feed that is wrong through
  the window is wrong in the average. The security
  model's [price feeds](#price-feeds) section states what bounds a price's age and source.
- The caps are shares of the house's capital at the time of a fill, so a fall in capital does not shrink what is
  already held.
- The vault's exit and the house's net asset value value a held bet at the yes price's mid, not at the price it
  would sell back at, because a holding's position leaf carries one mark and the vault's contract is unchanged. An
  exit happens only after the system has stopped, so the half of the spread between the two cannot be traded
  against, and the difference is at most that half spread on each contract held. A void expiry's strikes keep their
  last mark while their refunds are paid, so an exit from a checkpoint between two of those ticks values a holding not
  yet refunded at that mark rather than at what its holder paid, and for those few ticks the house's net asset value
  counts it at that mark too.

## Senior notes

From protocol V95, outside USDC can enter the house as senior notes: a claim in USD that grows by a
coupon and takes losses only after the house's junior equity, its net asset value less the notes'
value, is gone. Notes earn no MONKEY and no share of profit.

What the engine guarantees:

- A subscription moves only cash its account could withdraw, on the account key's signature and a
  screening, and moves it to house cash at par, so it changes neither the junior equity nor the
  cash a staker can be paid. It is refused while staking is not initialised, since the coupon
  accrues only at staking epochs' ends.
- A note's value is `min(1, max(0, NAV) / claims)`, so notes lose only once the junior equity is
  gone, and then in proportion to their claims. A holding is worth its claim at that value, rounded
  down. NAV here, as for the junior equity and the capacity, leaves out the house's own deposits
  still awaiting finality, which a reorganisation could reverse.
- An epoch close measures its distributable excess after what the notes are owed out of net asset
  value, from net asset value and from cash alike, after the coupon has accrued into every holding to
  the epoch's end however late the staking mirror lets the epoch close. What the notes are owed is
  exactly `min(max(NAV, 0), claims)`, as the junior equity reads it, so the rounding of a written-down
  note's value never reaches stakers. No note principal or accrued coupon is distributed, to stakers,
  the operator or bug bounty awards.
- The coupon accrues in commands that each take at most four epochs' ends. A command stamped past
  more of them accrues four and is deferred, so a long gap with no command cannot hold the
  sequencer on one walk of every holder, and the node's ticks that follow accrue the rest, as they
  catch up rollovers. A change of terms waiting to apply takes effect at its time as the accrual
  passes it, and no distribution epoch closes before every ended epoch has accrued. An activation,
  a turn taken and a refused benchmark snapshot are not deferred, and an applied snapshot reports
  its outcome with the deferral.
- New claims, with the coupon the subscriber's holding has accrued, stay within k times the junior
  equity, counted in full from the liquidity floor up and below it only as far as house capital given
  with no claim since the notes started covers it. An account with a redemption queued cannot
  subscribe, so no subscription is paid out without its own notice.
- A redemption is paid in ticket order, no earlier than the notice in force when it was asked for,
  at a note's value when it is paid, and only from house cash. A redemption that falls due while
  house cash cannot pay it waits with the queue behind it, and keeps the coupon it earns while it
  waits. A payment takes the claim as last accrued and accrues nothing, as every other claim stands
  in a note's value, so holders redeeming together are paid pro rata.
- Only a passed normal vote sets the terms after genesis: the operator's own commands, the trading
  server's own commands and the fast path are refused in every state. Each term stays within bounds
  the protocol version fixes. While notes are outstanding, a change worse for holders waits out the
  cut notice in force, which is always longer than the redemption notice, and until the last queued
  redemption is due, so a holder who asks to redeem as the vote applies is due before it.
- Each holding is a position in the state tree, at entry 0, in a market marked at a note's value,
  so the vault's exit pays it from the exit's root with no contract change. No market can be
  listed at that market's id, and no pricing, margin, close-out, exposure, financing, toxicity,
  volume or corporate action path reads the notes.
- `engine carry` refuses a log in which any notes are held, so a move to a new vault cannot lose them.

Known limits:

- Seniority rests on the junior equity, which the daily distributions hold near the liquidity floor.
  Once a loss takes it, the notes take the next loss. At launch the junior equity starts at zero,
  which is why the notes open only at the floor or on donated capital.
- The coupon accrues whether or not the house earns. Through a quiet stretch it can hold the junior
  equity below the floor, and so hold every distribution back, for a long time.
- Stakers, through the members they elect, vote on the coupon they pay. The cut notice is the
  holders' only protection against a vote that lowers it.
- A redemption is paid at a note's value on the marks of the command that pays it. One that falls
  due while the notes are written down, however briefly, takes that value, and the claim it names is
  gone.
- A run of redemptions is paid in ticket order as house cash allows. While house cash is short, every
  holder behind the first unpaid redemption waits, however small its own.
- The exit pays a holding from the client pool, beside every client's equity, at the value in the
  exit's root. When the vault holds less than the root's claims, the holding shares the
  shortfall in proportion with clients, rather than ranking after them.
- An account's notes count in the exit's claim for the account, so they cover its own unpaid
  trading losses there, though the engine does not count them as margin.
- The holding's position counts in the account leaf's `openPositions`, as a market leaf at the
  notes' id does in the root. A path that read either as a tradable market would misread the
  account; the engine reads the notes only through their own state.

## The move to a new vault

A deployment can move to a new vault and start a new log whose genesis carries, from the old log's
final checkpoint, each account's MONKEY entitlement, the emission schedule with its totals, and every
bug bounty award. The genesis carries no stake. It records the point to which the old log had
mirrored the staking contract and the old log's total staked, and the new log then mirrors the kept
staking contract's own events again, from its deployment to that point, as it mirrors any. Only the
trading server sequences a carried genesis, in its genesis, after staking is initialised and before
anything is credited, staked, entitled or awarded. Distributions, balances, positions, orders,
approvals and deposits are not carried, and each carried award owes its whole amount.

The engine proves every carried value against the old log's checkpoint root, which the genesis
names, so a host or a configuration author cannot alter a value. The old log's remaining state,
proven against the same root, must record the old vault and its chain as its client
authentication, the carried sequence number as its last instruction, protocol V90 or later, and
rotation's switch off. The engine checks that the carried sets are complete. The entitlements must
sum to the old log's total entitled, and the awards must run from id 0 to an id at which the root
proves no award. Because every value is at least zero and every account is carried at most once, no
account with a positive entitlement can be left out. A part that fails any check is refused, and the
trading server refuses to serve a log whose genesis holds a refused part.

While the stakes are mirrored again, the new log's mirror reads only the staking contract's events,
names no turn, and goes no further than the old log's point; no registry, schedule, vote or fault
event mirrors, as those blocks hold the old log's history; and no distribution epoch closes. The
mirror reaches the old log's point only at its block hash and only with the stakes summing to the old
log's total staked. Since the old log's stakes come from those same events, in the same order, the
new log then holds the old log's stake set, which `--carry-source` checks account by account. The
stakes add nothing to the carry, so no number of stakers, one-unit stakes included, can make a source
impossible to carry. The carry file is bounded at 1 GiB, about 700,000 entitlements with their
proofs. The genesis spreads over log segments that a member fetches whole, and an archive reader
takes a range of that size beside the range's other entries, as the archive's range that holds the
genesis may hold all of it.

At its first start, before its genesis, the trading server reads the chain at a `finalized` block
through the custody providers. It carries only from the old vault's latest checkpoint, and only once
that vault's signer is retired, the registry follows the new vault, rotation's switch is off, the
registry's operator in effect has the configured operator key, and `MonkeyMinter` follows the new
vault. The configured registry must be the one the old vault reads, the configured staking contract
must be the one that registry records as the one it deployed, whose events the old log mirrored, and
`MonkeyMinter` must mint the token that contract holds. A configuration author therefore cannot carry
from an older root of the old vault, nor continue the carried stakes on another staking contract. The
carried emission schedule must have the period budget and start that `MonkeyMinter` was deployed with.

`MonkeyMinter` keeps one count of the MONKEY each account has claimed across every vault it has
followed, so an account can claim from the new vault only what its carried entitlement adds to what
it has claimed already. No emission period before the new log's first instruction after its genesis
allocates MONKEY. The first instruction past the carried period closes that period with no weight,
and cancels every later period up to its own.

The old log mirrored every staking and registry event up to the carried point. The new log mirrors
none of the registry, schedule, vote or fault proof events there, whose references it does not
hold, so mirroring one of them again would apply it twice. Once the stakes are mirrored again, or
at the genesis when the old log held no stake, the trading server's scan continues above that
point, and the engine refuses a staking, registry, schedule, vote or fault proof event from a block
at or below it, and a completed scan there.

Replaying the new log alone verifies that every carried value is in the logged root, that the root
is the state after the logged sequence number of a log whose custody was the logged vault, that the
carried sets are complete, and that the stakes mirrored again sum to the old log's total staked at
its point. `engine replay --carry-source` also replays the old log to the carried sequence number,
requires the old log's signed checkpoint there to hold the carried root, and requires the carried
state, and the stake set the new log holds once its stakes are mirrored again, to equal the old
log's state there.

Known limits:

- A replay cannot tell that the carried root is the old vault's final accepted checkpoint. That is a
  fact about the chain, which the trading server reads at its first start. `--carry-source` ties the
  root to the old log's signed checkpoint at the carried sequence number, and a verifier compares it
  with the old vault's `checkpointRoots` there and its `latestSeq`.
- The old log must stay published for good. Without it, a replayer can check the carried values
  against the logged root, but cannot tie that root to the old log's history.
- A carry loses the old log's open emission period. The tooling refuses an old log whose open period
  has results, and the old log is frozen before its final checkpoint, but the engine cannot check
  that the period was empty, because the period's results are not carried.
- A carry loses any award vote that passed in the old log and has not applied, any distribution the
  old vault has not paid, and the old log's cap on award payments. The old vault's exit pays its
  unpaid distributions in its own currency.
- From the old log's last drawn turn until a rotation set adopted after the move has waited out its
  seven-day notice in the new log, no standby can be promoted. Only the timelock's install fallback
  can replace a failed operator in that time.
- The old log's schedule and vote contract stay on chain. Once rotation is on, anyone can draw turns
  on that schedule, and its rotation set can vote there. The new log mirrors neither.
- A log carried under protocol V90 or V91 has the engine's refusal only once it activates V92, from
  the point its own scan has completed then, as the
  [version list](../crates/core/src/protocol/versions.rs) describes.
- The stakes mirrored again rest on the custody providers' quorum, as every mirrored event does.
  The new log reads them from the staking contract's deployment block, which its configuration names
  and which the first window checks the contract has no code before. A window that still misses an
  event leaves the stakes short of the old log's total, so the mirror never reaches the old log's
  point and no epoch closes; such a log must be abandoned before anything is deposited to it.
- Every one-unit stake stays in the new log's state and is mirrored again into its first segments,
  at the cost of the gas that staked it.

## The enclave and its keys

The trading server runs inside an SEV-SNP enclave built from a reproducible image. Its attestation
report binds the enclave's signing address, the id of its ML-DSA-65 key, the SHA-256 hash of its
configuration file and the hash of its TLS key. `engine verify-attestation`, and the browser build of the same code, check a
report's certificate chain, measurement, policy, CPU model, firmware versions and configuration
against a release manifest.

AMD numbers each firmware and microcode security version per CPU model, so a release manifest lists
each CPU model it accepts, with the lowest versions it takes from that model, and a report's
versions are compared with its own model's only. A report names its model three ways, and all three
must agree with one entry: its CPUID family, model and stepping, which reports carry from version
3, so a version 2 report is refused; its VCEK's product name; and the product line that the AMD
root and intermediate above that VCEK are named for. `--processor` and `tee.processor` must name
that product line too. The launch release accepts Siena (EPYC 8004) alone, and accepting another
model takes a new release, with that model's own minimum.

The enclave's keys are sealed on the host's disk under a key that the SEV-SNP firmware derives from
the chip, the launch measurement, the guest policy and the committed firmware versions, with the
configuration's hash bound to the ciphertext. Neither the host nor another release can open them,
including the same code under another configuration.

A trading server opens or seals its keys only while the vault names its release as the current
release, and only in the vault's current generation of that release, which every change of the
current release raises. It reads the current release at custody finality, except from a daily turn's
boundary, when it reads the turn that the finalised schedule names at trusted time. Keys are sealed
or handed over only once that generation has taken the change into account. A release that the
timelock has superseded therefore never signs again from its old sealed file, even if it is named
again later.

The keys move to a new release only after the vault names it, and only after each release attests the
other over a challenge fresh to the connection. Neither the keys nor the delivered secrets go to an
enclave of that release unless its request carries the signature of the standby key that it sealed, and
that key is the successor's promotable key or an admission by the key that answers for the successor
names it, as [Elections and daily turns](#elections-and-daily-turns) describes. An enclave takes a
peer's quote, in a handover, a standby key's vouch or a log check, only from a CPU model that its
attested configuration's `[[tee.cpu_models]]` lists, the release manifest's entries, at that model's
own minimum, never at its own platform's versions. A trading server whose own processor its list does
not admit raises the Critical `cpu_model_unlisted`. The operator's tool holds an enclave receiving
secrets to the release manifest's entries the same way. The keys travel encrypted to the new release's
attested one-time key, and the new release takes them only if the vault already names their signing
key. The encryption is HPKE with the X-Wing KEM, which combines X25519 with the post-quantum
ML-KEM-768, so a recorded handover stays private unless both are broken. Every handover challenge and
request, and every delivery offer, names the KEM. A successor or an `engine admin` from before X-Wing
cannot read the challenge or offer of a release with it: the successor stops before it sends a request,
and the tool before it encrypts anything. A holder with X-Wing refuses a request that names no KEM,
which only a connection altered after its challenge carries, and the operator's tool with X-Wing
refuses an enclave from before it, naming both formats. A release that has stopped in order to hand
over its keys serves new releases until one confirms. A trading server that the vault does not name as
signer signs nothing and serves only its attestation. The handover endpoint is public, so the holder
sends each connection its challenge at once and serves the requests one at a time. One address holds at
most two of its 64 connections. A connection that sends no request within five seconds of its challenge
is dropped. With every place taken, or both of the new connection's address, the oldest connection
there that has not sent its request gives its place up to the new one. The new release fetches its
quote's vendor collateral before it connects, so its request follows the challenge by one quote. The
delivery listener holds connections the same way, and quotes for at most eight of them at once.

The holder reads what names a successor's release in two ways before it stops. Its checkpoint
endpoint, a single provider, reads the vault's current release, its generation and its fold at the
endpoint's finalized block or, from a daily turn's boundary, the turn that the finalised schedule
names there, with the registered release and admin key of the turn's member. A strict majority of
the custody providers must then read the same at that block, which they must name by the same hash
and hold final. Any difference refuses the request, raises the Warning
`checkpoint_endpoint_disagrees`, and sequencing goes on. While the custody providers' latest agreed
block shows a turn naming the operator, that read fixes the successor's release itself, and the
endpoint can only refuse. At the endpoint's block, the custody providers also read the registry's
rotation switch and the operator that it names, which answer for a successor that no turn names.
The delivered secrets move only once the endpoint and the custody
providers each read the registry's rotation switch off, both at the finalized block and at the
latest.

The trading server's credentials reach it only encrypted to a one-time X-Wing key whose quote proves
that an enclave of the release holds it. They are its RPC provider keys, its market-data vendor keys and
key pairs, its screening source key, the seed relayer's Ethereum provider and beacon
node URLs, and its alert webhook URLs. The operator's tool checks the quote against the release
manifest before it encrypts the bundle, and the bundle must carry the signature of the operator key
in effect. For an operator with an ML-DSA-65 key id, that is both halves of its pair, and a bundle
signed with ECDSA alone is refused. A bundle moved to a new release is held to the operator that the
new release's configuration names in the same way. The attested configuration names which secret
each field reads, and fixes each RPC provider's origin, so a bundle, even one signed by a stolen
operator key, can change a provider's key but never which provider credits deposits. Secrets are
sealed per release, a recorded delivery does not decrypt on a later connection, and an election
moves none of them.

Known limits:

- The upgrade into X-Wing is the one handover a release with it takes under DHKEM(X25519): its successor
  takes the keys and the delivered secrets from the running release from before X-Wing in that release's
  format, and raises the Warning `handover_classical_kem`. A quantum computer that recorded it could read
  them. The keys are classical keys, which it reads from their public halves anyway. The delivered secrets
  are rotated after that upgrade.
- X-Wing comes from the `hpke` crate over RustCrypto's `x-wing` and `ml-kem`, none of which has had a paid
  or independent audit. The `x-wing` crate describes itself as implementing
  draft-connolly-cfrg-xwing-kem-06. `hpke`'s README names draft-ietf-hpke-pq-04 and
  draft-connolly-cfrg-xwing-kem-10, and its X-Wing source cites draft-ietf-hpke-pq-03. The KEM's name,
  `0x647a`, stays the same across those drafts, so a dependency update that changed X-Wing's bytes would
  leave the releases on either side of it unable to hand over. A vector recorded from this build pins
  those bytes in a test, and a change to them needs new tags and a new KEM named in every message.
- The hardware quotes exchanged in a handover, and the delivery of secrets to an enclave, are built
  to the firmware's guest interface, but have not yet run on SEV-SNP hardware. The SEV-SNP sealing
  key and the image's Secure TSC launch have run on one test host, an AMD EPYC 8224P.
- A release sets its firmware floor only as a minimum of the reported firmware versions for each
  CPU model. The verifier reads a report's mitigation vectors, which record the vulnerability fixes
  the host has had the firmware verify, but requires none, so a fix that needs that host step rather
  than a newer firmware version is not enforced.
- Each CPU model's floor is only as current as the release that sets it. A fix that AMD ships after
  the release, with a higher version for the model, is enforced only by a new release with a higher
  floor. An enclave holds a peer to that floor, not to its own platform's versions, so a peer of
  the same model whose firmware is behind the holder's, but at or above the floor, is admitted.
- The configuration and the release manifest carry the CPU model table separately: the manifest
  cannot name the configuration it lists the hash of. If they differ, a verifier and an enclave
  take quotes from different CPU models or at different floors, so the release process keeps them
  equal.
- AMD has not published the layout of version 4 of the attestation report, and the verifier reads
  it with version 3's layout, which is an assumption. If version 4 placed bytes that the host or
  guest chooses (`HOST_DATA`, `REPORT_DATA`, or the ID block's `FAMILY_ID` and `IMAGE_ID`) at an
  offset the verifier reads, such as the measurement, whoever chose them could satisfy the
  comparison with the release manifest. The verifier does not check this: the mitigation vectors
  are read without comparison, so not every field it reads must match the VCEK's certificate, the
  release manifest or the served bundle. The assumption rests on two facts: public parsers read the
  version-4 reports that SEV firmware 1.55.31 issues with version 3's layout, and every published
  revision has added fields only in space that version 3 reserved.
- With the mock enclave, the stand-in for the sealing key is derived from public values, so anyone
  can compute it.
- Two copies of the current release that the host runs from copies of one disk can both open the
  keys. The vault accepts one copy's checkpoint and the other copy stops on the conflict, but until
  it stops, its signed API answers still verify.
- A release taking over the keys checks the running release's certificates against the host's clock.
  The vault's naming of the key bounds this.
- Peers on many addresses that open new connections faster than a new release quotes can still keep
  it from the keys, and from a delivery, for as long as they keep it up. Where the host's forwarding
  hides peers' addresses, so that the guest sees them all as one, a single peer can.
- A superseded release refuses its own sealed copy only by reading the vault's current release
  through the checkpoint RPC endpoint, which the trading server trusts for the vault's state. A
  superseded release that is still running keeps signing until it hands over its keys, and raises
  `release_superseded`. A flaw in a release that has already run still needs a signer rotation.
- A holder admits a skip's member, and hands it the keys, from the latest block that the custody
  quorum agrees on, before the skip is final, as [liveness and promotion](#liveness-and-promotion)
  describes.
- A holder whose checkpoint endpoint disagrees with the custody providers, or runs more than a
  minute ahead of their finality, keeps its keys and its secrets until they agree, so a faulty
  endpoint can stall a handover. A strict majority of the custody providers is trusted for what it
  reads, as it is for deposits.
- A host that restores an older sealed file of delivered secrets gets the older bundle, whose
  version the enclave's attested status shows. Nothing bounds such a restore more tightly, so the
  operator revokes a rotated credential at its provider.
- Until the log is recovered, the operator key in effect for a delivery is the one the attested
  configuration names, which can be a key the log has since rotated away from. Once the trading
  server serves, it is the key the log records. While the registry elects operators, each trading
  server takes bundles only from its own configured key, and under daily turns, until an installation
  ends them, whether or not rotation is still on.
- The image's kernel takes input from the host that the launch measurement does not cover, and does
  not yet bound it: the data disk's filesystem, the ACPI tables, the emulated devices and the
  network configuration.
- The trading server relays the vendor's certificate chain and revocation list for verifiers that
  cannot reach the vendor. A verifier pins the vendor's root certificates itself, but a host that
  blocks the trading server's fetches delays a revocation until the served list's `nextUpdate`.

## The enclave's clock

Every bound on time rests on the rate of the enclave's monotonic clock, as do the Roughtime round
trips that place trusted time and, with them, `time.max_drift`. The enclave image launches with
Secure TSC. The guest's timestamp counter is the processor's, scaled to the frequency that the host
requests at launch by a factor that the SEV-SNP firmware sets and the host cannot change afterwards.
The guest kernel reads that frequency from the hardware.

- The trading server refuses to start when the hardware reports the guest counter's frequency as
  below 1000 MHz. Below that, the firmware has rounded the host's request below the unit the
  hardware counts in, and the kernel calibrates against clocks the host emulates. At 1000 MHz or
  more, the whole-megahertz reading differs from the true frequency by at most 0.1%.
- The launch measurement covers the Secure TSC setting. A verifier refuses a release whose stated
  `guest_features` lack it, and the launch digest, which anyone can reproduce by rebuilding
  `measurement.json`, ties that statement to the launch.
- The kernel keeps time on that counter, and kvm-clock, whose scale the host writes, is turned off.
  Nothing the host supplies after boot can mark the counter unstable, because the kernel has no
  frequency scaling and no ACPI processor driver.
- A trading server with real attestation refuses to start when the host has had the kernel mark the
  counter unstable at boot, which would move the kernel to a clock the host emulates.

The trading server does not take its time from the guest's wall clock, since the host sets it at boot
and it runs at whatever rate the kernel's frequency gives. Once its first trusted time sample arrives,
its clock is monotonic time moved onto true time by the signed Roughtime samples, and inside the
enclave it sets the wall clock to that clock, at each sample and every 10 seconds between them,
whenever the two are more than 100 milliseconds apart:

- The first sample sets the clock. Otherwise the clock never steps or runs backwards but after a gap
  in samples. It runs at a rate fitted across the last three hours of samples, within 0.5% of monotonic
  time's, and slews, at no more than 0.25%, towards the times within half a second of every time that
  the last 30 minutes of samples agree on: where every course of true time through each sample's whole
  second, at a rate within 0.5% of monotonic time's, puts it.
- A sample that puts true time more than `time.max_drift` from the clock does not move it, and
  sequencing halts with `clock_drift`. After a gap longer than the 60-second grace, by which time
  sequencing has halted, the bound widens by 1.25% of the time since the clock last took a sample, as
  far as its projection can have drifted (monotonic time within 0.5% of true time's rate, a fitted rate
  of up to as much again and a 0.25% slew). A sample within it sets the clock, so an honest outage
  recovers without a restart; one beyond it halts.
- The host cannot forge a sample. By delaying replies it can move the clock within the samples'
  uncertainty. While samples keep arriving, it can steer both the fitted rate and the slew, so the
  clock runs at most 0.75% faster or slower than monotonic time. Monotonic time, on which the bounds
  above rest, is not disciplined by the network.

[The enclave guest](enclave.md#the-guests-clock) describes the guest's clock in full.

Known limits:

- These steps have run on one SEV-SNP host, an AMD EPYC 8224P, where every guest launched with
  Secure TSC. The trading server's refusal of an unprotected clock has therefore not been seen on
  SEV-SNP hardware.
- On that host the guest kernel's TSC frequency is 0.2% below the frequency at which the guest's
  counter runs, so monotonic time runs 0.2% fast, past the 0.1% that the frequency check bounds.
  Every bound kept in monotonic time therefore runs out 0.2% sooner in true time there.
- Roughtime readings carry whole seconds, which the servers round down. The clock is slewed towards
  times within the newest sample's second and within half a second of every time the samples agree on.
  A host that delays replies more one way than the other moves those seconds, and the clock with them,
  by up to half the delay. With honest servers and replies as slow each way, the clock settles within
  50 milliseconds of true time once rounds started at different fractions of a second agree, within an
  hour of its first sample, ten minutes after a gap shorter than the three hours the rate is fitted
  across, and half an hour after a longer gap, which loses the fitted rate. Until then it is within
  about half a second of true time, but for a guest more than 0.25% off true time's rate, which drifts
  faster than the slew corrects until five minutes of samples fit its rate, at the start and after a
  gap that lost it: by up to about a second and a half on a guest 0.5% off.

## Public certificates

With `[api.tls.acme]`, a public certificate authority (CA) certifies the enclave's attested TLS key
for the API's domain, so a browser can trust the API without checking the attestation. The trading
server answers the CA's TLS-ALPN-01 validation itself. `engine ct-watch`, which runs outside the
enclave, raises the Critical alert `unattested_certificate` for a certificate for the domain whose
key no verified attestation names.

The X25519MLKEM768 key exchange combines X25519 with the post-quantum ML-KEM-768, so a recorded
session stays private unless both are broken.

- The trading server's API takes it from any client that lists it, in whatever order the client lists
  its groups.
- On every connection the trading server makes, it offers X25519MLKEM768 first, and the other side
  chooses.
- These offer nothing else, so they refuse a peer without ML-KEM in a trading server's place:
  - `engine admin`;
  - `engine ct-watch`'s reads of the trading server;
  - every link between trading servers: a standby's or member's follow of the operator's stream, its
    standby-key vouch request, its archive and daily-snapshot reads from a trading server, a successor's copy
    of its predecessor's log and a promoted member's fetch of missing commands.
- Archive reads from a mirror or from the bucket, which third parties serve, offer X25519MLKEM768 first and
  accept a classical exchange. So do the command line's reads of an archive's or a snapshot directory's URL
  (`--log`, `--snapshots`), which may name a mirror. What they serve is checked against listings, signatures
  and the vault's root either way.

Known limits:

- A browser that does not check the attestation also trusts any other certificate a CA issues for
  the domain. The host can obtain one for a key outside the enclave by answering the CA's
  TLS-ALPN-01 validation on the port it forwards, and so can whoever controls the domain's DNS.
- The domain's CAA record narrows issuance to one CA and to TLS-ALPN-01. With sealed keys,
  `accounturi` records narrow it further to the ACME accounts the enclaves hold. These are the
  account sealed with the turn's keys and, with rotation on, the account sealed with each member's
  standby key. A host that deletes the sealed keys forces new ones, which the vault must register.
- `engine ct-watch` learns a key only from a verified attestation of an enclave that its
  `node.enclaves` names, the vault's signer and the standby keys that a promotion can make the
  signer. A new signer, or a promotion to a key the list leaves out, raises `attestation_unverified`
  until the list names it, and its certificates raise `unattested_certificate` past the grace period.
- `engine ct-watch` raises its alert only once a Certificate Transparency log that it follows shows
  the certificate, and only after a grace period, ten minutes by default, in which no verified
  attestation has named the key. It must be running before the first such certificate is issued,
  unless it is configured with a `start_index` that reads back far enough.
- It checks the signatures on tree heads, but not consistency or inclusion proofs, so a log that
  shows different views to different clients can hide a certificate from it. It sees only the logs
  it follows.
- A peer that does not choose ML-KEM gets X25519, P-256 or P-384, which a quantum computer could break
  to read a recorded session. That covers a browser without ML-KEM, and a venue, provider, mirror or bucket
  whose server prefers a classical group. Each venue connection's log line names the key exchange it agreed
  on.
- A trading server on a release with hybrid TLS refuses to follow one on an earlier release, to vouch with it
  or to read its archive. One on an earlier release still follows one on a release with it, since the API
  serves a client without ML-KEM. A release that brings hybrid TLS in therefore goes to the operator in
  effect first, then to every member and standby.
- A CA's TLS-ALPN-01 validation of the API's domain gets the group the CA's validator prefers.
- The trading server's own TLS key and its certificates are ECDSA, as the web PKI issues them, and a
  third party's are whatever its CA issued. Only the key exchange is post-quantum.

## Post-quantum cryptography

A quantum computer that could break elliptic-curve cryptography could forge an ECDSA signature from
its signer's public key, and read a recorded session whose key exchange is classical. Where the
trading server controls both ends, it pairs each classical scheme with a post-quantum one, and the
pair holds while either half holds.

- **Key exchange.** TLS uses X25519MLKEM768, as [Public certificates](#public-certificates)
  describes. The handover of the enclave's keys and the delivery of its secrets use HPKE with X-Wing,
  as [The enclave and its keys](#the-enclave-and-its-keys) describes.
- **The enclave's identity.** The enclave holds an ML-DSA-65 key (FIPS 204) beside its secp256k1
  key. It generates the key inside the enclave, seals it beside the secp256k1 key and hands both over
  together, so the key stays the same across restarts and upgrades, with two exceptions: the first
  upgrade from a release without one generates it in the successor, and a promotion installs the
  promoted standby key's own. The seed travels only under X-Wing: keys that arrive over the one
  handover a release takes under DHKEM(X25519), from a release from before X-Wing, carry none, and a
  successor refuses any that do. A holder names its keys' format in its challenge, so a successor
  that cannot read the seed stops before it asks, and the holder refuses, before it stops, a request
  that names no format, or names it outside what the successor's quote binds. The attestation binds the key's
  PQ key id, the keccak-256 hash of its 1,952-byte public key, and `/v1/attestation` serves the public
  key. The enclave's journal key, a third random secret sealed and handed over with them, keys the
  chart history's row authentication, which therefore owes nothing to the secp256k1 key.
- **Signed answers.** Every signed API response carries an ML-DSA-65 signature over the text
  `engine.hybrid.v1` and the response's digest, beside its ECDSA signature over the digest.
  `engine verify-response`, the `engine-wire` crate and the browser verifier check ECDSA first, then
  ML-DSA under the attested key, and accept the response only when both verify. The verifier requires
  the ML-DSA signature because the identity it verified names the key, never because the response
  carries one, so a response whose ML-DSA signature is stripped is refused.
- **Signed stream frames.** Every frame carries an ECDSA signature over its digest, which hashes the
  frame before it, and a chain point carries an ML-DSA-65 signature over the text `engine.hybrid.v1`
  and its digest, which therefore covers every frame before it on the connection. Heartbeats, the
  server's `close` frame, and a message frame once a second, 128 frames or 64 KiB of messages have
  passed since the last point are chain points, and a message of 64 KiB or more goes alone, after a
  bare point over the frames before it. `FrameVerifier` in `engine-wire`, the browser verifier and
  `engine verify-frames` show a frame once its ECDSA signature verifies, and refuse the connection at
  a chain point whose ML-DSA signature fails, and when the oldest unconfirmed frame waits longer than
  the heartbeat interval plus 2 seconds, on the verifier's own monotonic clock, or than 512 frames.
  The server's heartbeat interval is at most 5 seconds, which a verifier that does not know the
  interval assumes.
- **A follower's key.** A standby or rotation-set member that follows the operator's stream requires
  its chain points under a key it fixes itself. A standby takes the key whose id its `[standby]
  pq_key_id` names, from the same verified attestation as its `enclave`. A member takes the key the
  operator's attestation binds only once its own enclave has verified the quote over the bundle, under
  its own provider, CPU models and guest policy, and the bundle names the vault's signer. The release
  the quote proves must also belong, by the registry's `releaseOwner`, to the candidate the registry
  names, or belong to a candidate and have signed the newest log head, as the key holder that a member
  follows while a down successor's turn waits for its skip. That head is one the vault's current signer
  key signed, which a host without the key cannot forge, so it names only the release that holds the
  keys. A release belongs to a candidate only by the timelock's approval or installation, or the
  deployment, and for good, so a release that the named candidate has moved off still passes. That is
  safe because the bundle must name the vault's signer: a release's code binds only its own keys, so
  only an enclave that holds the signer's keys produces such a bundle. A member holds the key for the
  vault's signer and signer epoch it checked it under, since the signer's keys move together at a
  handover, reads the epoch at every stint, and keeps the key across its own turns. A member that hands
  the signer's keys over then holds the ML-DSA key they carry, for that signer and the vault's signer
  epoch it reads right after the handover while the vault's signer is still that enclave: its successor
  holds those keys, and its handover already checked the successor's quote, so the member follows it at
  once whether or not it held a key of that epoch before. When that read fails, or names another signer,
  the member checks the successor's quote in full before following it. At a new origin,
  as at each turn, it follows at once when the origin presents that key under the same signer and
  epoch, and checks the origin's quote in the background, under Warning `operator_quote_unverified`
  when that fails, so a turn waits on no vendor collateral. A new epoch, as a promotion or a
  `setSigner` that installs the same address again makes, or another key is checked in full before
  anything is followed.
- **Messages between trading servers.** Each is signed on both halves, and the receiver takes the
  ML-DSA key from what its own enclave verified, never from the message alone.
  - A standby key holds an ML-DSA-65 key beside its secp256k1 key, sealed per release as
    `engine.sealed-standby.v2`. Its attestation binds the key's id.
  - A successor's standby key signs its handover and secrets requests. The request's report data,
    which its quote binds, names the standby key and its ML-DSA key's id. The holder takes that id
    from the verified quote for a promotable standby key, or from the admission, whose digest names
    it, for an admitted one.
  - The handed-over key signs the successor's confirmation and the holder's acknowledgement.
  - The operator's enclave key signs each log-check question. A member verifies it under the ML-DSA
    key its followers checked, or it handed over itself, for the checkpoint's signer. The member's
    answer carries, beside its quote, which binds its standby key, that key's signature. The operator
    holds that key to the member's promotable standby key wherever the schedule lists one, as a strict
    majority of the custody providers reads it at the vault's finalized block.
  - A member's standby key signs its liveness statuses. The operator requires the ML-DSA half once
    its enclave has verified the attestation of that key, and from then on. Until then, as while the
    member's vendor collateral does not answer, it counts the status on the ECDSA key the schedule
    lists, under Warning `standby_key_unattested`, so the operator's liveness never waits on a
    member's collateral. A member keeps the latest attestation beside its sealed standby key, and its
    member link serves it, or one quoted at its open, from its first answer. The operator asks a link
    that did not answer its attestation question again with that link's first answered status, so the
    outgoing operator's first status after a handover counts on both halves. A member quotes that
    attestation afresh, with fresh collateral, in a task of its own beside the link, once a turn,
    15 minutes before each turn boundary, and a day before its collateral's revocation list lapses, so
    each turn's operator is served one that verifies. A quote taken within 30 minutes before a boundary
    serves for it. The member serves a fresh quote only once it verifies as a verifier checks it, and
    tries a failed one again after 5 minutes, the last one still served. The task starts no quote
    within 5 minutes of a boundary, where the member may be taking its own turn, and its take reuses
    the collateral that quote fetched.
  - A holder names the hybrid signatures in its challenge, which an earlier successor cannot read,
    and refuses, before it stops, every request signed on ECDSA alone. The one exception is the
    upgrade into them: a successor takes the keys and the secrets once from an earlier holder, on
    ECDSA alone, under Warning `handover_classical_signatures`.
- **Checkpoints and withdrawal authorizations.** The enclave signs each checkpoint it posts to the
  vault, and each withdrawal authorization, issued or reissued, on both halves: ECDSA over the vault's
  digest, and ML-DSA-65 over the text `engine.hybrid.v1` and the digest. The vault records each signer
  epoch's pair, the enclave's address and its ML-DSA-65 key's id, and takes a checkpoint or pays a
  withdrawal only when the ECDSA signature recovers the epoch's address and then the ML-DSA signature
  verifies under the epoch's key, as [the vault's governance](#the-vaults-governance) describes. A
  trading server whose vault names its address with another key id serves only its attestation, under
  `signer_unregistered`, as it does for another address, until the timelock installs its pair. `engine replay --custody-config` with the signer's key from `--pq-key`
  checks each checkpoint's and authorization's ML-DSA half against the vault's epochs, a checkpoint the
  vault took under the epoch it recorded it under, refuses one that fails or is missing, and reports the
  newest checkpoint's verdict.
- **Daily snapshots and recovery files.** The enclave signs each daily snapshot, recovery cache,
  history head and catalog head on both halves: ECDSA over a digest under the file's own tag, which
  names the PQ key id of its ML-DSA-65 key, and ML-DSA-65 over the text `engine.hybrid.v1` and that
  digest. Each file carries the ML-DSA-65 public key, which a verifier takes only as the key of an id it
  fixed before reading the file. A start, a member's replica, a standby's copy and a handover
  successor's copy take a daily snapshot only under the pair the vault records for its checkpoint, as
  [the published log](#the-published-log) describes, and a node's start takes a recovery file only
  under a `[snapshots]` pin, which names the pair. `engine replay --snapshots --custody-config`, whatever
  key `--signer` names, checks each snapshot of the current format that a range went on from
  against the epochs its checkpoint may be signed under, as it checks that checkpoint, refuses one whose
  signature verifies under none of them, and reports how many it verified, how many fell in an epoch
  with no ML-DSA key, and how many were of an earlier format, which it does not check.
- **The operator's admin key.** Once the log records the id of the operator's ML-DSA-65 key, every
  administrative instruction, every secrets bundle that the operator delivers, and every admission
  by the operator key that the log records carry an ML-DSA-65 signature beside the ECDSA one, and
  each is refused without it, as
  [trading rules and the operator's bounds](#trading-rules-and-the-operators-bounds) describes. The
  operator keeps the ML-DSA-65 key outside the enclave, in a file encrypted with AES-256-GCM under a
  key that scrypt derives from a passphrase.
- **The published log.** Each command keeps its ECDSA seal, and its signer covers the log with ML-DSA-65 at
  chain points. A `pq` entry signs, under the text `engine.hybrid.v1`, the keccak-256 of the text
  `engine.log.pq-seal.v1`, the chain id, the vault, the signer's address, the seq of the command it covers, the
  command seal chain's link after that command, the cumulative command prefix after it, and the seq of the signer's
  previous seal. The prefix hashes every command, with its events and seal, since the log's start, so one seal
  covers every command before it, and the previous seq chains each signer's seals, so a seal the host removes breaks
  the next. The enclave signs them on a thread of its own and writes one a second or more after the last while
  commands arrive, at the next second once the log goes quiet, before every checkpoint entry, and before a
  handover, drain or stop ends its log. Under flow a seal the thread signs lands after commands the sequencer stamped
  meanwhile, so at least every 5 seconds a batch's end asks for a seal over its last command and holds the commands
  stamped while it signs, appending them after it: prices are stamped and applied throughout, and only the batches
  held wait for their sync, about a signing's time. The 5 seconds bound how far a log head, a member's confirmation
  and a promotion's start trail the log under flow, well inside the liveness rule's heartbeat interval. A `signer`
  entry carries the ML-DSA public key in each segment before the signer's first seal there. The entries stand outside the command prefix, so no seal, link or prefix that a client,
  a member or the chain already holds changes.
- **What requires the log's seals.** `engine replay`, the node's recovery, a member's replica and a standby require
  the seals of a signer whose identity they hold from outside the log names an ML-DSA key: a v2 attestation, the
  node's own key, `--pq-key`, a standby's `pq_key_id`, or a member's attested key. A `signer` entry gives only a
  candidate key, and under an expected id only one with that id: a replay adopts it once a seal of its signer's own
  run verifies under it, and drops that signer's other candidates then. A candidate no seal verifies under is never
  adopted, conflicts with no identity and is never counted as cover, and several wait at once, so a `signer` line a
  host puts where nothing binds the log's lines, an archive's or a mirror's copy, the part of a log before the
  enclave's first MAC, or a copy another signer wrote, blocks no genuine key and gives none of its own. The replay
  state of a daily snapshot a replay goes on from carries each signer's adopted key and the candidates waiting at its
  checkpoint, the adopted keys held to the identity expected; a snapshot that carries a signer's last seal but not its
  key is refused, and the whole log replays. From the signer's first seal on, each of its runs of commands
  that ends before the log's end must end on a seal, its runs before its first seal are covered by that seal, and a
  whole replay refuses runs that no seal of their signer ever covers. Stripping a seal or a signer entry is therefore
  a refusal, never a downgrade. `engine replay` prints "PQ-covered through seq N; M commands after it", or that the
  cover is unchecked when it was given no identity or replayed the log in ranges, and checks only each signer's last
  seal in full unless `--every-seal` checks each, since the last covers every command before it.
- **The enclave's own recovery.** Each batch the enclave writes ends with a `mac` entry, and a `mac` entry stands
  right before each checkpoint entry: HMAC-SHA256 truncated to 128 bits under a key derived from the journal key,
  over the text `engine.journal.v1`, the chain id, the vault, the
  entry's own place in the log, the seal chain's link before it, and the SHA-256 of the bytes of every line, its
  line break included, from the `mac` line before it, that line included, or from the log's start, through the line
  before it, whatever segment files they are in. A MAC that verifies therefore binds every line since the MAC before
  it, `signer`, `pq`, `mac` and `withdrawal` lines as well as commands and checkpoints, and that MAC's own bytes,
  which bind the lines before it in turn. The enclave makes a MAC over no lines only when its read of the log began
  after the last `mac` line and found none, as on a log from before the journal that the local window trimmed; that
  MAC binds its place and link alone. Before it replays its log, a start finds the last of its own MACs in the
  newest segments and cuts the complete entries after it, a batch a crash cut short or a tail the host appended,
  unless the posted log head, the vault's checkpoint or a handover's final checkpoint names a later seq, or such a
  checkpoint is among them. Then it changes nothing and refuses under Critical `log_tail_unauthenticated`, as it does
  on a log that holds no MAC of its own and no anchored checkpoint in its newest segments. The sealed keys keep a
  handover's final checkpoint until a checkpoint of the successor's own follows it, so a restart before the
  successor's first MAC still has that anchor. A log with no MAC or seal of its own but such a checkpoint,
  as an earlier release's whose checkpoint the vault holds, is cut back to that checkpoint, with a warning and no
  alert, unless the posted log head names a later seq; when another signer wrote that checkpoint, as on a standby's
  takeover copy that a new key starts on, the MAC that signer wrote right after it stays, as every follower's copy of
  that signer's log holds it. The walk to that MAC starts only where the log's hash chains
  bind every command before it: the log's start, an anchored checkpoint, or one of the enclave's own seals over the
  command right before it. It stands only at a MAC of the enclave's that verifies, never at the place it started:
  a seal binds the commands before it but not the lines since the MAC before it, which only the MAC after it binds,
  so a batch whose MAC is missing is cut back to the MAC before it. In a run of the enclave's writes, from a command
  it sealed or a checkpoint it signed to another signer's command, every MAC is its own, so one that does not verify
  ends the walk there. A checkpoint's signer and signature stand outside the command prefix and the seal link, so a
  checkpoint naming another signer ends no run: every signer's first entry after another's is a command. The replay checks every MAC in those runs again, in the bytes it reads itself and in every
  segment it reads, the segments before the walk's included, and refuses under Critical `log_tail_unauthenticated`
  at the end of its read if one does not verify; it requires that the log end at one of the enclave's MACs, at an
  anchored checkpoint or, when another signer wrote it, that signer's MAC right after it, or at the log's start, so
  a tail or a line the host writes between the cut and the replay is refused too; and it holds the enclave's own seals to its key, each of its runs ending on one from its first seal
  on, a start from a snapshot taking each signer's last seal before it, and its key, from the snapshot's replay
  state. A promoted member's restart checks its copy the same way. Until its first command it has written no MAC
  there, so the promotion seals the end of the copy it verified, by that entry's offset, the seal link after it and
  the SHA-256 of the copy's lines since its last `mac` line through that entry, with the keys it reseals; the walk
  and the replay take the copy through that end as through a MAC of the enclave's own, and hold every MAC after it to
  the enclave's key. The end binds none of the outgoing signer's `signer` entries or seals before the copy's last
  MAC, so the promotion seals that signer's checked identity with the keys too: each restart holds that signer's
  entries and seals in the copy to it, and a copy that ends on that signer's command must end on its clean seal.
- **Log heads, confirmations and promotions.** A posted log head, the liveness rule's tip and a member's
  confirmation name only a command that a `pq` seal follows with no command between, once the signer seals: once a
  seal of its verifies or a key of its is adopted, since a `signer` entry's candidate or a seal no key verified is
  something a host or a mirror makes. A
  promotion goes on from the outgoing signer's last such seal, which keeps every run end in the log sealed: the
  promoted member cuts its copy back to it, dropping the failed operator's commands after it, up to about 5 seconds
  of them under flow and about a second when it is quiet, which the operator acknowledged and no member confirmed.
  The members and standbys holding those commands cut their copies back to the same seal when the promoted
  member's log does not hold them, and follow on, never below the last such seal they took from the operator into
  memory, since the host may take seals out of a copy's files; a copy whose files show an earlier one pages the
  rollback. The replaced operator's own trading server does not cut the commands its keys sealed: it sets its log
  aside as evidence and pages `superseded_tail_set_aside`. Handovers pass a turn's key from member to member, so a
  member that held it in an earlier turn cuts the tail quietly only when the copy shows it was another member's: its
  latest `TurnTaken` names another member, under the tail's key, with no promotion or skip of the turn to this member
  mirrored since and no later turn begun by the tail's end. A skip's mirror and its member's own `TurnTaken` reach the
  log only once the skip is final, so a member a skip passes a turn to writes a record of it beside the keys it seals
  for it, before its first command, and keeps a tail under that key in that turn by it. A member that cannot read the
  keys its release sealed, or the tail's sealer, or cannot show the tail was another member's, takes it as its own and
  keeps it the same way. It reads only the keys its own release sealed, so a replaced operator that comes back under
  another release cuts its tail as any other member does, unrecorded. A promoted member whose copy, once cut, does not read back to the seal is refused under Critical
  `promotion_start_refused`. A promotion holds the outgoing signer to the identity its
  followers checked, never to what the copy alone shows: its ML-DSA key is always part of it, so a copy holding a command of that signer
  and none of its seals is refused, since a host could strip them, and a `signer` entry is no seal; with no key confirmed, the
  copy is built again under the key a follower checked, which a member seals with its standby keys so a restart
  during the operator's outage, its own promotion's included, still holds it until the vault's signer epoch moves
  past it to another epoch. A trading server that hands over its keys also seals their ML-DSA key with its standby
  keys before it stops. It seals that key only while the vault still names the key's address as its signing key. It
  tries for at most 20 seconds. A restart right after the handover then holds that key as if a follower had checked
  it. A trading server whose seal failed holds no such key until it follows the successor. A restart that finds a
  sealed key reads the vault's signing key and signer epoch before it holds that key again, and tries that read for at
  most 20 seconds. The promoted trading server may hold neither a key a follower checked nor the key it handed over.
  It then reads the vault's record of the latest signer epoch before the promotion whose signing key is the copy's
  last, looking back at most 64 signer epochs. That record names the epoch's address and the PQ key id of its ML-DSA
  key. The server takes the ML-DSA key that the copy's seals of that signing key verified under. It takes that key
  only when its keccak-256 hash equals the recorded id, so no other key can stand in for it. With no such key, the
  promotion is rejected under Critical `promotion_start_refused`. The copy
  must also stand as a whole replay of it would, each of the outgoing signer's runs covered by its seals and the copy
  ending on its clean seal, or the promotion is refused the same way.
- **Log heads and fault proofs.** A log head's ML-DSA-65 signature signs its digest under the text
  `engine.hybrid.v1`, and its ECDSA signature signs that digest bound to the ML-DSA signature's keccak-256,
  so no relayer can post, relay or prove a real head with another ML-DSA signature. `LogHeads` checks the
  ECDSA signature on every head and stores the ML-DSA signature's keccak-256 with the head's digest. It checks
  the ML-DSA signature against the signer epoch's ML-DSA key, which the vault records, only for a head that
  binds the epoch to an assignment, latches an assignment, changes the release the key holder is read from,
  or is the epoch's first head signed since the latest turn drawn while the registry named its own operator
  began. Anyone can verify any other head later (`verifyHead`) against the stored hash. Each verified head becomes the
  epoch's verified head, which names the key holder and is the head a promotion or skip fixes, so a head
  whose ML-DSA signature was never verified moves neither. A member's liveness caller verifies the newest
  head before it promotes, so the promotion fixes that one. Every other head moves only the heartbeat
  clock on its ECDSA signature. `LogHeads` emits each head's ML-DSA signature in the head's log, whoever relayed
  the head and however. Off chain, the trading server checks each head's ML-DSA signature, read from that
  log, before it freezes on the head or refuses to start below it, and each
  member's liveness caller checks it before it records the head as one its copy has seen. A head whose
  signature fails is never acted on and raises the Critical alert `log_head_pq_invalid`. `FaultProof`
  checks both signatures of both heads.
- **Standby keys.** A standby key is a pair, an address and an ML-DSA-65 key, which the member's enclave
  seals and attests. The enclave that vouches for it, the vault's signer or a standby key the schedule lists
  as promotable, checks its attestation, rebuilds the blob of its ML-DSA-65 key, and signs with both halves a
  digest that names the key's address, its ML-DSA-65 key's id and the code hashes of the blob's halves. The
  schedule's registration checks both halves, ECDSA first, under the voucher's pair: the vault's signer
  epoch's, or the promotable standby key's as its own registration recorded it. Then it stores the blob in
  the key store the vault's verifier reads, which must record the vouched code hashes for the key. So
  neither half of a vouch pairs the address with another ML-DSA-65 key or blob. A promotion installs the
  recorded pair as the vault's signer in a new epoch, whose checkpoints, withdrawals, log heads and fault
  proofs need both halves, as every epoch's do.
- **Libraries.** The enclave signs with AWS-LC, through `aws-lc-rs`, with hedged randomness. Every
  verifier runs RustCrypto's `ml-dsa`, pinned to one version, so the trading server, the command line
  and a browser reach the same verdict on the same bytes. Tests check that both agree with a third
  implementation, libcrux, on keys derived from a seed and on accepted and refused signatures.

Known limits:

- Every other signature that the enclave makes is ECDSA alone: the checkpoints of a server with no vault
  to post them to. A quantum computer that recovered the enclave's secp256k1 key could forge each of them.
- A daily snapshot of format 3, which an earlier release wrote, carries ECDSA alone. A start passes it
  over, so a trading server, a member or a copy that holds only such snapshots replays its whole log
  until its first snapshot of the current format; a replay in ranges still reads it, as it checks each
  range's state and replay state against the range before.
- `engine replay --custody-config` holds the signer's key from `--pq-key` and the keys the log's
  `signer` entries carry. An epoch's ML-DSA halves whose key neither gives are reported unchecked, not
  refused; the vault checked them when it took them.
- On a log that records no ML-DSA-65 key id for the operator, the operator signs administrative
  instructions and secrets bundles with ECDSA alone, and the engine follows the registry's pairs only
  once its configuration names the operator's key, from which it records one. A quantum computer that
  recovered such a key from its public key could forge what it signs.
- A quantum computer that recovered the enclave's secp256k1 key could post log heads that only move the
  heartbeat clock, which `LogHeads` takes on their ECDSA signature. It could keep an assignment beating,
  or overtake the honest heads, block the operator's posts and force a promotion or the governance
  fallback. Such a head names no key holder, latches nothing, enters no fault proof and is fixed by no
  promotion, and every trading server and member that reads it acts on nothing it says. It risks
  liveness, never funds.
- A client may show a frame before a chain point confirms it, and a follower's copy takes each entry
  as its frame's ECDSA signature verifies, since nothing waits for a point. A connection that ends,
  or fails, after its last chain point leaves the frames since then confirmed by ECDSA alone: from an
  honest server, frames sent within a second, fewer than 128 and under 64 KiB of messages, since it
  sends a bare point over its last frame before trusted time halts its frames. A client resumes after
  the newest log message a point confirmed and takes the rest again, so a forged message that a cut
  connection left unconfirmed is replaced or contradicted. A standby or member whose stream fails a chain point stops
  following it, but keeps the entries it already took.
- The commands after a log's last `pq` seal are covered by ECDSA alone: about a second of them, as many as
  follow the signing of the last seal under sustained flow. The enclave's journal MACs keep a host that forges
  ECDSA from appending to the enclave's own log, but a host can still roll back the tail that no anchor outside the
  log names at a restart, as it could before the seals.
- A journal MAC binds only the lines of the enclave's own runs of writes. The lines of a log before its first MAC,
  as a release's from before the journal wrote them, and of a copy another signer wrote before this enclave took it
  at a promotion or a takeover, but for those since the copy's last MAC that a promotion's sealed end binds, are
  bound on disk by the commands' seals and links alone, as are those of an archive or a mirror. A `signer` line a host
  puts there is a candidate key that no seal verifies under, so it is never adopted; a host that also replaces a
  signer's seals with its own, signed under its key, has that key adopted for a signer the replay holds no identity
  for, as an audit given no identity takes it.
- Between a genuine `signer` line and its seal, a flood of 64 or more of the same signer's keys, or of 64 or more
  distinct signers' lines, evicts the genuine key, whatever the replayer expects. It happens only in a copy no MAC of
  the enclave binds, an archive or mirror range or a backfill, and it is a refusal, never an acceptance: a standby
  expecting the operator by id refuses that backfill under `standby_backfill_refused` and falls back to the
  operator's own stream, and an audit that expects nothing takes those seals as unchecked.
- A read of the log that begins at the checkpoint of a daily snapshot or a recovery cache whose writer put no `mac`
  right before it, as a release before those MACs, when no segment within three before it on the host holds a MAC,
  as after the local window removed them or behind a batch longer than three segments, cannot know the lines its first
  MAC binds: that MAC binds nothing the read checks, so a line the host puts between the checkpoint and it stands. The
  enclave's first MAC after such a start on a log from before the journal binds no lines either. A checkpoint with a
  `mac` right before it, in its segment, has none of this: a start from a daily snapshot whose replay state says its
  writer put one there refuses a copy without it, and a recovery cache's signed catalog boundary pins the bytes of the
  checkpoint's segment through it.
- A promotion drops up to about 5 seconds of the failed operator's acknowledged commands under flow, and about a
  second when it is quiet: those after its last seal that no command separates from the command it names, which its
  successor could not show the operator's key covered.
- A follower takes the tip of an operator on a release from before the seals as final, as before, until that
  signer's first seal: such a log holds none to require. Its frames' chain points cover what it receives live.
- `engine replay --snapshots` checks each range's seals apart and leaves the commands' cover unchecked across
  ranges: a range that ends before the log does requires no signer's runs in it covered, since the seal that covers
  them may come in a later range.
- RustCrypto's `ml-dsa` has had no independent audit. Its two published advisories, a timing leak on
  the signing side and accepted repeated hint indices, were fixed before the pinned version. Because
  both signatures are required, a flaw that accepted a forged ML-DSA signature would still leave the
  ECDSA check, and a flaw that refused a valid one would refuse genuine answers until a release
  replaced it. The static build of AWS-LC in the release image is outside its FIPS 140-3 validated
  module.
- Attestation stays classical, and it is the root of every key transfer. The chip's VCEK signs the
  SEV-SNP report with ECDSA P-384, under AMD's RSA-4096 chain. A handover and a secret delivery give
  keys to whatever enclave a quote vouches for, so whoever could forge a VCEK signature could present
  a one-time key of its own. Each handover request must also carry the signature of a standby key
  that the holder accepts. The holder takes that key's ML-DSA half from the request's quote, or from an
  admission that the admin key signs, not from the pair the schedule registered. The admission
  is signed with ECDSA alone unless the admin key is the operator key of a log that records its
  ML-DSA-65 key id.
  A quantum computer that could forge the VCEK signature and the standby key's, or the admin key's,
  ECDSA signature would therefore receive the enclave's keys, its ML-DSA key included. A secret
  delivery binds no such key, so the same forgery would reveal the delivered secrets. The release
  manifest's format version and `engine-verify`'s report parser are where a post-quantum attestation
  chain would enter, once AMD offers one.
- A member's statuses count on its promotable standby key's ECDSA half alone until the operator has
  verified that key's attestation, as the Warning `standby_key_unattested` shows. The operator's
  trading server keeps a key it verified across its turns, but not across a restart of its process. A log-check answer
  from a member with no promotable standby key rests on its quote alone, as before.

These parts are outside the trading server's control and stay classical until their owners move:

| What | Algorithm | How it moves |
| --- | --- | --- |
| Wallet signatures on requests: orders, withdrawals, declarations, notes, reissues, session-key registrations and revocations, sub-account and transfer requests | EIP-712 over secp256k1 | A protocol version adds a post-quantum scheme to a request's authorization once wallets sign with one, reading each account's key from an on-chain record. |
| Ethereum accounts: relayers, candidates, voters, stakers and deployers | secp256k1 transactions | With Ethereum's transactions. The trading server's code needs no change. |
| The timelock's multisig and the guardian | secp256k1 owners of a Safe | The timelock replaces the owners once the Safe accepts post-quantum signers. |
| USDC | None of the trading server's | None. |
| SEV-SNP attestation | ECDSA P-384 VCEK, RSA-4096 AMD roots | A new verifier path under a new release manifest format, once AMD ships a post-quantum chain. |
| Roughtime | Ed25519 | The server list is configuration. |
| Web PKI certificates, the ACME account and Certificate Transparency logs | ECDSA P-256 or RSA | A new certificate key type is a code change in a release. The ACME CA is configuration, and the key exchange is already hybrid. |
| RANDAO, beacon block roots and the Arbitrum bridge | BLS signatures, SSZ proofs and the bridge's address alias | None. They move with Ethereum and Arbitrum. |
| The console's WalletConnect transport | X25519 and Ed25519 | None. It moves with WalletConnect. |

The symmetric primitives, at the sizes the trading server uses, are not affected: AES-256-GCM for
the sealed keys, ChaCha20-Poly1305, HMAC-SHA256, and the keccak-256 and SHA-256 hash trees and
chains.

## Elections and daily turns

The operator registry elects the operator, and the operator in effect is the one that the registry
currently names. Each admin key the registry names is a pair: its secp256k1 address and the PQ key id
of its ML-DSA-65 key. A candidate registers the pair only with both halves' signatures over one EIP-712
digest that names the candidate, the address, the PQ key id and the key's next authorisation nonce, so
no ECDSA authorisation can be paired with another ML-DSA-65 key. The registry checks the ECDSA half
first, then the ML-DSA-65 half through the verifier the vault names (`Vault.pqVerifier`), which only
the vault's timelock repoints, and refuses an admin key or an ML-DSA-65 key that another candidate
holds. The timelock's `installOperator` and the deployment name a pair the timelock vouches for, as it
vouches for the enclave key it installs with `setSigner`. The admin key pair that signs the operator's
instructions follows the registry's elections, which the engine mirrors from finalised chain events
(from V111). While rotation is on, the vault's
current release follows the operator in effect, and an elected release takes the enclave's keys and
the log from the incumbent's enclave from the election's effective time. The registry elects again
only once the last election has taken effect, so an election that the engine mirrors while the one
before it still waits for the mirror to pass its effective time takes effect after that one: the
earlier winner's key signs from its own effective time until the later winner's, however many a
catch-up mirrors at once. While rotation is on and an election hands the key over or names the key in
effect, the node takes secret deliveries from its own operator's key only, whichever election is waiting,
and its handover alerts follow the first election that names another operator.

Once the registry names a schedule, the operator rotates daily among the members of a rotation set.
When an election closes, it adopts a rotation set, which takes effect seven days plus the finality
margin later. Each daily turn begins at a boundary at 22:30 UTC. From the turn's draw deadline, one
day before its boundary, until the boundary, anyone can draw the turn from the set in effect at the
draw deadline, with a seed relayed from Ethereum. A turn's admin key signs from its boundary only
when a set mirrored at least seven days earlier names it, counting from the first of the unbroken
run of mirrored sets that named its candidate with that key, and from V111 with the same pair. A set
names each member's pair, and refuses a PQ key id named twice. The schedule's turn assignment names
its member's address alone, as its set adopted it, so a turn takes the PQ key id that its set named
beside that address: the two come from one adoption and cannot disagree. The registry pairs an admin
key's address with the first ML-DSA-65 key it registers with, for good, so a set never draws a
candidate that registered the address again under another ML-DSA-65 key.

From the boundary, the vault names the turn's release, in the generation the schedule fixed, without
a transaction. Both enclaves of a handover accept the turn's member from the finalised schedule once
their trusted time reaches the boundary. From then on, the turn that the schedule names is the only
holding of the keys that either enclave accepts. The incumbent hands over only a turn its own log
accepted. Once it has stopped for a member whose transfer never confirmed, it hands over a turn that
the turns its log held at the stop show it will accept, up to seven turns ahead. A host that holds
back an enclave's Roughtime replies can therefore delay a handover, but cannot bring it forward.

The turn's release and assignment are public, so an enclave that runs the member's release on any
SEV-SNP host proves both. The holder therefore also requires the member's own enclave. Every request
must carry a signature over its report data, which binds the connection's challenge, the one-time
key the keys are encrypted to and the assignment, by the requester's standby key. That key is sealed
in the requester's own enclave for its release, so another enclave of the same release holds another
key. The holder takes the key as the member's only in two cases:

- the schedule lists it as the candidate's promotable key at the custody quorum's latest agreed
  block, which only the candidate's account registers;
- the schedule lists no promotable key for the candidate, and an admission names the key, with its
  ML-DSA-65 key's id, for the member's release, signed by the turn's admin key (`engine admin
  sign-admission`). The candidate
  signs one before its first registration lands, after its own release move voids the key, as in an
  upgrade in office, and after a promotion consumes the key. A registered key ends every earlier
  admission's use.

A handover that no turn names binds the successor the same way. An election's handover before a
schedule is named needs an admission by the admin key of the operator that the registry names, for
the release that the registry names, both read by the custody quorum at the checkpoint endpoint's
block. An upgrade while rotation is off, and its move of the delivered secrets, need an admission by
the operator key that the incumbent's log holds in effect, signed with both halves of its pair once
the log records its ML-DSA-65 key id. The host carries the admission to the successor, and can only
withhold it: it names a key that no other enclave holds.

A holder that the schedule names again in a new generation, after a turn that nobody took, seals its
live keys in that generation on its sequencing thread before it logs `TurnTaken`. No copy is
therefore sealed after it has stopped for a handover. A member earns the operator's share from its
enclave's `TurnTaken` to the end of its turn, and an incumbent past its turn earns nothing. A
promoted member holds the office until the next turn applies. The operator in office before the
first turn earns nothing after that turn applies, at its boundary or at its mirror if that is later.

Known limits:

- Elections are mirrored from finalised events, so the incumbent's host can delay an elected key's
  takeover. Only the custody watcher's stall alerts bound that delay.
- Whoever can withhold every seed relay until a turn's draw deadline chooses between that turn's
  relayed seed and its fallback, as [the seed relay](#the-seed-relay) describes.
- A member's listing and admin key are read when the draw lands. A deregistration, or a withdrawal
  of approval, that lands within the draw window therefore lets the drawer choose the outcome by
  ordering the draw around it.
- A close's eligibility share and quorum count only the votes for listed candidates, so stake that
  votes for no listed candidate moves no close. Votes for a listed candidate without a promotable
  standby key count towards the quorum's total and are no part of the votes that any eligibility
  share is of. Enough of them hold closes below the quorum: each such close adopts no one by votes,
  keeps the latest set, less the members no longer listed under their adopted keys, bonded under the
  minimum or with no votes, at weights no higher than their votes, and adds no candidate, until that
  candidate holds a key or the votes move.
- A close reads the votes at the moment it runs, so stake delegated only through one close counts in
  full. Enough of it behind a candidate that a close may take by votes makes the quorum and puts the
  other candidates under the eligibility share, so that candidate can be the whole set for that set's
  time in effect.
- Nothing in the trading server draws turns. A turn that nobody draws leaves the member before it
  named.
- A turn drawn within a finality period of its boundary waits for finality, as does the handover
  after a promotion made within a finality period of the next boundary. The member keeps its copy of
  the log meanwhile.
- Turns are a day long. The `short-turns` feature, which makes a turn five minutes long and a set's
  notice one turn, is for development only. A `production` build does not compile with it, and a
  production trading server refuses to mirror a schedule whose `turnLength()` is not a day.
- A host can stall a handover in three ways. It can withhold a successor's admission. It can delete
  the successor's sealed standby key, so that its enclave seals another. It can rewrite the holder's
  challenge so that it no longer asks for a standby signature, which a holder from before that check
  does not send, so the successor sends none and is refused. The handover then waits until the
  host relays the messages unaltered, or the key that answers for the successor signs an admission
  of the new key, or, for a turn's member, the candidate registers it.
- An admission names a key, its ML-DSA-65 key's id and a release, and stays good for them: nothing
  revokes it but a change of the key that signed it or, for a turn's member, a registered standby
  key. A host that kept a copy of an admitted enclave's sealed standby key and its admission can
  therefore take the keys
  into that enclave again if the vault names the same release again, before the enclave that the
  operator meant to admit. The enclave runs the same code, so it signs only honest states, but its
  host can then stall. Changing the configuration makes a new release, which no earlier admission
  names.
- A trading server activates its build's newest protocol version at boot, and an older build cannot
  read the log after that. Every member of the rotation sets must therefore run a release that
  implements a version before any member's trading server activates it.

## The seed relay

The seed relay carries the RANDAO mix that seeds each daily turn's draw from Ethereum to Arbitrum.
`SeedRelay` on Ethereum sends a seed only with a proof against a beacon block root that the EIP-4788
contract holds. The proof must show that:

- the block header hashes to that root;
- its state's `fork.current_version` is one that the deployment accepts;
- its slot lies after the epoch's last slot, and before `randao_mixes` reuses the epoch's index;
- the state holds the seed at that index.

`SeedReceiver` on Arbitrum accepts a seed only from the relay's aliased address, only for the epoch
that the schedule fixes for its turn, and only before that turn's draw deadline, from which its
answer for the turn is final. Relayers run in members' trading servers under `[seed_relay]`. A
relayer's beacon node, Ethereum providers and signing endpoint are reached through the host and are
untrusted. Each read that decides what it relays is a strict majority's or is checked again on
chain, so a wrong answer costs a relay, never a wrong seed.

Known limits:

- The relay trusts Ethereum's consensus for its block roots. The mix itself can be biased by the
  proposers of the epoch's last slots, each of whom can withhold a block and so choose between two
  mixes.
- The relay trusts Arbitrum's inbox for delivery. Arbitrum One's sequencer can hold a relay's
  message for 24 hours before anyone may force its inclusion, and a relay that misses the draw
  deadline is refused. The schedule therefore gives a relay two days.
- A turn with no relayed seed draws from a fallback, which is the last relayed seed hashed with the
  turn's number and with the hash of the Arbitrum block in which the fallback was first fixed after
  the deadline (`SeedReceiver.fixFallback`). No fallback is known while the set that draws from it
  can still be chosen. Whoever can withhold every relay until a deadline chooses between the mix and
  that fallback.
- Arbitrum's sequencer, which makes each block and orders every call, can steer a fallback turn's
  draw by grinding the recorded block's hash. It can also leave the turn undrawn, with the member
  before it named, by withholding the record for more than 256 blocks after that block. A relayed
  seed is unaffected by either.
- Once the block is made, its hash is public, and members' trading servers configured with
  `[liveness]` record it within seconds, whether they are following or holding a turn. Withholding
  the record otherwise takes a time when no such trading server is running.
- No turn draws before the first seed arrives. After the timelock replaces the receiver, as after an
  Ethereum fork, a turn with no seed in the new receiver draws from the last drawn turn's seed,
  hashed in the same way.
- Nothing relays by itself, and `[seed_relay]` is optional. A relayer raises the Critical alert
  `seed_missing` when a turn whose draw deadline has passed has no seed, once the receiver holds an
  earlier one.
- The relay reads each fork's `BeaconState` at the indices of one of two layouts: Electra's, whose
  fields fill a 64-leaf tree, as Electra's and Fulu's do, and Gloas's progressive container. It
  counts epochs from 12-second slots. It accepts only the fork versions it was deployed with, each in
  the layout it was deployed with, and the relayer hashes only Fulu and Gloas states.
- A later fork stops relays until a release of the trading server reads its state and, unless its
  version was listed at deployment, a new relay and receiver are deployed. Turns draw from the
  fallback meanwhile.

## The log check before withdrawals

While a turn is in effect whose set names two or more members, the enclave signs a withdrawal only
for an approval at or below the head of the log that the last check verified. Turning
rotation off leaves the drawn turns in effect, as the vault's `rotationEnabled()` counts them, so they
still hand the keys on at their boundaries and the check applies until an installation ends them. A
check is another member's verification of the log through a checkpoint:

- At a handover, the check is the successor's own replay of the log through the checkpoint it was
  handed.
- At a promotion, the check is the promoted member's replay through the vault's checkpoint that the
  promotion fixed, unless that member sequenced part of the range, as after its own upgrade.
- While a member holds a turn, the check is an attested verification of a checkpoint, bound to the
  turn's boundary, its assignment and the vault's signer epoch: at a boundary that the holder holds on
  through, of the first checkpoint after its `TurnTaken`, and within the turn, of the latest checkpoint
  written once one covers the earliest approval that waits past the verified head. The holder's enclave
  asks the members of the turn's order, first to last, in questions it signs, and a member answers
  only from the checkpoints it verified under that signer. These are checkpoints that the trading
  server writes anyway, so a turn with no withdrawals asks for no check past its boundary's.

A member may answer only if it sequenced none of the instructions since the last verified head,
under any release, and runs no release that did. The log's `TurnTaken` instructions, the promotions
and skips that the schedule records, and the keys' own record of each release that handed them on
past that head decide this. A member promoted or skipped to after the assignment in office, a member
with no handover endpoint, and the holder's own candidate are not asked.

An approval made during a turn therefore waits for the check of a checkpoint that covers it, the
latest written when its check comes due. That check usually lands while the checkpoint is on its way
to finality, so with members answering, a withdrawal is signed as soon as the vault holds its
checkpoint, as without the check. Payouts stay anchored to the roots that the vault accepted, and a
member of the set cannot be paid on a branch that no other member holds. The verified head is sealed
with the keys after every check while the check applies, so a handover carries the latest one, a
host that restores an older copy only delays payouts, and with none the next check covers the
holding of the latest `TurnTaken`.

Known limits:

- A skip that a reorganisation removed is never mirrored. A promotion's standby keys, and an older
  copy of the keys that a host restores, record only the handovers that they themselves saw.
- A check binds a release, not a host. A host that also runs another member's release can feed that
  enclave the branch it withholds, and have it verified.
- The rule bounds neither delay nor censorship. A host that keeps its trading server from asking, or
  members that do not answer, hold payouts until one answers or until the next handover, and
  `log_check_pending` is raised after 30 minutes. A check stays on its checkpoint until a member
  verifies it or the turn changes, so approvals after that checkpoint wait for that check and then
  for their own.
- A boundary whose turn nobody drew logs no `TurnTaken`, so approvals wait for the next drawn turn.
- A start from a snapshot past the verified head cannot say who sequenced the range. It asks no one,
  and raises `log_check_unattributable` until a full replay or a handover.
- A trading server's start, and a member's replica, take a daily snapshot only of a checkpoint that
  the log on the host holds, at or before the vault's finalised one, and, where the vault accepted a
  checkpoint at the snapshot's sequence number, of the root that the vault accepted there. A snapshot
  of a checkpoint that the vault did not accept rests on the vault's later checkpoint, which its replay
  must reach. The state and the replay state at the snapshot's checkpoint are the signer's word: a
  signer that signed a false one is caught by any replay that passes the checkpoint, in ranges or
  whole, not by the start.
- The host can withhold the newer snapshots, so a start goes on from an older one and replays more of
  the log, or remove the log's segments before the newest usable snapshot's checkpoint. A start with no
  usable snapshot then puts the segments it lacks back from the archive's bucket before it replays the
  whole log, as does a start with a posted head older than the links the snapshot carries, and a
  rebuild of the account history index puts back those it takes, and each refuses to serve where neither
  the bucket nor an archive mirror gives them back, the rebuild under `history_recovery_failed`. A start
  never takes a snapshot the vault has not finalized.
- A trading server or a member that started from a daily snapshot did not replay the log before the
  snapshot's checkpoint, so its own check at a handover or a promotion counts only for a range that
  starts after that checkpoint, and a member answers another's question only for a range that starts
  after it, which the question names under the asking enclave's signature. A member starts from a
  snapshot before the turns of the member in office, where the last check's range starts while each
  check counts, so its own check at its first take counts; after a check that did not count, the range
  may start earlier, and with two members in the set payouts then wait until the set changes, as after
  any check that does not count. A trading server set up
  to take no turns signs no withdrawal while the check applies, and raises `log_check_unavailable`.
- Instructions other than withdrawals stay exposed to a branch that the host withholds, for at most
  one heartbeat interval past the newest sequence number that another member confirmed.
- With a one-member set, or with no turn in effect, as once an installation ends the turns, only the
  posted roots gate payouts.
- After rotation is turned off, no turn is drawn past those already drawn. The holder of the last
  drawn turn keeps asking for checks within it. An approval that a trading server holds while it does
  not hold that turn, as before the log mirrors a promotion into it, waits for the installation that
  ends the turns, and is then signed with no check of its range. `log_check_awaiting_installation`
  pages while one waits.

## Liveness and promotion

The schedule records each turn's assignment, which names the member that holds the turn, its
position in the turn's order and the generation in which it holds it. Each member's enclave also
keeps a standby key pair, an address and an ML-DSA-65 key, which another enclave vouches for with both
halves of its own pair and the member's candidate account registers, so that the vault can make that
pair its signer in a promotion. Block time on Arbitrum is divided
into slots of one heartbeat interval, and anyone may mark a slot as witnessed while it runs.

**Heartbeats.** While a turn names the operator, the operator's enclave posts an
`engine.log-head.v2` head as its heartbeat, normally twice per heartbeat interval. The trading
server posts a head only after one of its reads of the chain. The reads come at least six times per
interval, spaced so that a whole number of them makes half an interval. A read or a send slow
enough to pass the time a post is due delays that post to the first read after it finishes. One
failed or late head leaves at most one slot without a head, and a promotion needs
`heartbeatMisses` such slots in a row, at least three under any rule the schedule accepts. A turn's
first head under its assignment must land within the take window, at least two slots, and one failed
first head still leaves the next in time. At the first turn after none named the operator, the
trading server reads the chain every second from the moment its latest trusted time sample allows
that true time has reached the turn's boundary, on a monotonic clock running up to 500 parts per
million slow or fast and whatever the host clock reads, until true time has certainly passed the boundary
by 30 seconds or the turn's first head has been sent or its send has failed. The pace of a head it posted before the turn
does not hold that head back: it goes out at the first of those reads after the chain names the turn
and a member has confirmed the log, once any send the relayer still has pending from before the
turn has landed, as the next paragraph bounds it. Under the tightest rule at 49-second
slots, that is within half an interval of the boundary unless the agreed block and the confirmation
together trail the boundary by about 23 seconds. A first head 30 seconds and a read after the
boundary that then failed would, under an interval shorter than 90 seconds with a tolerance near
the interval, reach the chain in time only through the members' relays.

When the chain's newest head is older than five sixths of an interval, each member relays the newest
head that the operator signed. A head that a member's stream brings after that point is relayed at
once rather than at the member's next read, which could come after the head's signing time has left
the head tolerance. The operator's own heads are due every half interval, so members relay a head
only when the operator's posts fail or are slow to land. A send that the relayer's endpoint accepts
but that never lands holds the operator's later posts for one heartbeat interval from the send, and
up to one and a half intervals until the next post due after that replaces it at its nonce. Through
that time the operator still signs its heads, and the members' relays carry them.

The schedule's deployment sets the heartbeat interval, the number of missed slots before a
promotion (`heartbeatMisses`) and the take window (`takeWindow`), within bounds that the contract
enforces. At launch the interval is 140 seconds, a live head's signing time may differ from its
block's by up to 40 seconds, a promotion needs three missed slots, and the take window is two
slots. The deployment fixes the bounds that the timelock can later move these values within: 90 to
140 seconds for the interval, 30 to 60 seconds for the tolerance, three to five slots for the
misses, and two to four slots for the take window, under a switch budget of 20 seconds.

While the turn's set has another member, the enclave signs a head or a checkpoint only at a sequence
number that another member's enclave confirmed holding. The operator therefore runs, and posts
checkpoints, only while another member confirms its log. It stops accepting instructions once its
log runs more than one interval past the newest confirmation. A checkpoint is the log entry after
its sequence number, so the operator stamps nothing past a checkpoint until another member confirms
that sequence number. For a member current with the log, the pause lasts about one stream delivery,
one sync and one round trip. A checkpoint taken at the regular pace holds stamps for at most 250 ms:
if no member confirms its sequence number by then, it is not signed, stamping goes on, and the next
one covers that sequence number. So members that trail the log, as they do while they move to follow
a new operator, cost no prices. Once such checkpoints have been skipped for 30 seconds, the next one
waits for a member however long it takes, under Warning `checkpoint_deferred`. A handover's final
checkpoint always waits.

**Promotion.** Once `heartbeatMisses` witnessed slots pass with no head of the signer epoch, anyone
may promote the next qualified member in the turn's order. The vault then moves its signer to that
member's vouched standby key pair, in a new signer epoch, with no timelock. Detection takes
`heartbeatMisses` to `heartbeatMisses + 1` intervals after the last head that landed, 7 to 9.3
minutes at the launch values, and at most 10 minutes under the deployment bounds. Each promotion
adds the promoted member's start, and each member in the order that fails to start adds one more
detection window.

A promotion names the first member in the order that has a promotable standby key and never held
the keys of the turn, whether or not it was drawn or skipped to, and it names the key holder last.
Whether a drawn or skipped-to member received the keys is the key holder's choice, so the holder's
refusals never move one member ahead of another. The search runs from the current position through
every member of the set, so a promotion is refused only when no member qualifies.

The key holder is the candidate that owns the release which signed the signer epoch's newest verified
head, one whose ML-DSA signature `LogHeads` checked.
The registry binds each release to one candidate for good. The deployment's release belongs to the
deployment's operator, and any other release belongs to the first candidate that the timelock
approves it for or installs on it. A release that its candidate has moved off therefore still names
that candidate, and no other candidate can take the release.
A head counts only if its enclave signed it since the latest turn drawn while the registry
named its own operator began: the first turn, or the first after an installation. Without one, no
member has taken the keys in the epoch since then, so they are where the epoch found them. They are
with the member of the latest turn that a member took or a promotion reached; in a turn the epoch
began in, with the member whose registered enclave the timelock installed; or else with the source
of the earliest turn since, such as the operator in office when turns begin or after an
installation, whether or not the installed operator took the outgoing operator's keys. An
installation that keeps the signer epoch therefore assumes the outgoing operator handed the
installed one its keys; when it has not, the timelock installs a new signer. A skip that passes a
member holding the keys records it as having held them and as the epoch's key holder, so no
promotion names it in that turn, the next turn's skips pass it, and the next turn's promotions take
it last. A holder that withholds the keys therefore cannot take the turn itself, and cannot choose
whom a promotion names. It can still hand the keys to the member that a skip names next in the
order, which the seed fixed. The one case the chain cannot see is a member that the draw or a skip
named, took the keys off chain and has landed no head: the chain still names the earlier holder, so a
promotion can name that member ahead of the members it kept out, and the earlier holder is recorded
as having held the turn's keys. At the launch values, one skip falls due before an untaken turn's
promotion, which then waits out that skip's two-slot window, at whose end the next skip falls due with
it.

**Skips.** A turn's member takes the turn with its first head under its assignment, which `LogHeads`
latches. Once `takeWindow` witnessed slots pass with no latch, counted from the latest of the
boundary's slot, the assignment's and the last signer change's, anyone may skip the turn. The skip
passes the turn to the next listed member in its order that has held no assignment of the turn,
other than the key holder, in a new generation with no signer change. A turn whose current
assignment is a promotion is never skipped, since only missed heads move the turn on from a promoted
member. No skip happens while the guardian has retired the signer either, because no head can latch
then.

The deployment's minimum take window exceeds the handover's switch budget plus one interval plus a
head's inclusion, which the head tolerance bounds, at every interval the bounds allow. The
deployment sets the switch budget to cover the measured switch, plus the holder's and the
successor's reads of the turn's latest assignment after the stop. Each read takes ten round trips
to the custody providers in turn, or eleven while a provider's tip is past the agreed block.
The take window and the heartbeat rule in force always leave the first skip's member time to take
the turn before the promotion for an untaken turn could pass, and that promotion waits out the take
window of any skip that names the current assignment, however late the skip lands. The member can
sign its first head before its trading server stops, which happens 15 seconds ahead of any promotion.

**An untaken turn.** Once `heartbeatMisses + 1` witnessed slots pass after the later of the
boundary's slot and the last signer change, with the turn's assignment unlatched in a set of two or
more members, and no skip's take window runs, anyone may promote the next qualified member. This
holds even while the incumbent posts heads, which bind the incumbent's own earlier turn and latch
nothing. The incumbent, which
holds the keys, comes last. Its own standby key, which fences its old key out, is promoted only when
no other member qualifies.

Who qualifies does not move either count, so no listing, release or standby change brings a
promotion earlier. With no member qualifying, the promotion is refused after the incumbent has
stopped, and the governance fallback below applies. An unwitnessed slot restarts both counts, so a
chain outage across a boundary gives the member a fresh window.

**Handing over after a skip or promotion.** Skips and promotions act once Arbitrum's sequencer
confirms them. The key holder admits, and the member named takes, the assignment that the custody
quorum's latest agreed block shows, bound to the signer epoch, the turn, the assignment's position
and its generation. The holder reads it again before it stops and before the keys go, and the member
reads it again before it seals them. A reassignment in between therefore leaves the keys with the
holder, which then serves the member named.

A skip's member is admitted once the holder's log shows the skip's set naming it with notice, before
the log mirrors the skip at finality. The member's own upgrade to another approved release waits for
that mirror, so the log check never counts the member's instructions as another member's
to check. The member logs `TurnTaken` only once the mirror applies the skip, and the operator's
share for the time before that goes to stakers.

A member that took the keys and was then skipped keeps sequencing until it hands them to the member
now named, and earns the operator's share only until the log mirrors the skip. A holder whose skip a
reorganisation removed hands the keys to the member the schedule names again. A skip's member with
no copy of the log, or one restarting, reads the skip at its start in the same way, before the skip
is final.

A holder that the registry no longer names, such as one that a later skip or a reorganisation moved
past, does not restart as a holder, just as an incumbent past its boundary does not. It follows, its
keys stay sealed, and the turn moves on by a later skip or by the missed-head promotion. A running
member that handed its drawn turn to a skip's member takes the turn back once a reorganisation
removes the skip.

**The governance fallback.** Once no position in the order qualifies, the order is exhausted, and
the governance fallback applies. The timelock turns rotation off. Once the drawn turns have ended,
one timelock batch installs an operator with `installOperator` and then names its release with
`setCurrentRelease`. The last drawn turn's member stays named until the installation, so the vault
names that member's release until the batch and the fallback's from it, and never the release it
named before rotation turned on. The fallback takes at most the 10-minute
detection bound, plus the timelock's delay, plus up to two turns for the drawn turns to end. At
launch values that is below the 14-day exit period.

**The promoted member.** A promoted member starts at a block that the custody quorum agrees on,
before finality. It serves, from its first answer, the public certificate that its standby TLS key
obtained while it followed, so clients and following members verify it against public roots. A
member whose standby key obtained no certificate serves a self-signed one, and orders a public
certificate (`certificate_pending`).

The outgoing operator, once it returns as a member, sets aside the instructions its key sealed past
the last head its signer epoch posted, or all of them if it posted none, once a final block shows
that epoch ended. It then rebuilds its copy from the operator in effect, and raises
`superseded_tail_set_aside`.

**The old operator's stop.** The old operator stops by its own clock before the earliest promotion
on either path could pass. This assumes that Arbitrum's block timestamps lead true time by no more
than 10 seconds, and that its monotonic clock runs no more than 500 ppm slow. It also stops whenever
its reads cannot rule out a promotion within the 15-second margin, as through an Arbitrum sequencer
outage, or a lost custody quorum lasting about `heartbeatMisses` intervals. It resumes on its first
read after one.

For a set with no other member, a read showing that no promotion can pass keeps the operator
running, without a newer read, until 15 seconds before the later of the next turn boundary and
`promotionDueAt`. With no turn naming it, or no schedule, such a read keeps it running until 15
seconds after the first boundary at which a drawn turn could start. That boundary is a day after the
earliest rotation set takes effect, or at least eight days ahead if no set is in effect or waiting.
Until that boundary, from which another set may apply, such a read lets checkpoints pass
unconfirmed, and heads go out at the tip of its own set's turn only.

A signer that the guardian retired ends no run, but its heads no longer land, and `promotionDueAt`
goes on counting the retired epoch's deadline. The operator therefore fences itself once that
deadline nears. A signer that the timelock then installs starts a new epoch, with a fresh count.

Known limits:

- An Arbitrum reorganisation of the block at which a promoted member started can remove its
  promotion after the member has traded. The member then stops and raises `promotion_reorged`. It
  resumes only if a final block records the same promotion with the same commitments, and otherwise
  sets aside what it sequenced, and the key.
- Two copies of one key, which only a host keeping or restoring a sealed copy can run, can serve
  together until the losing copy reads the conflicting posted head. If the host blocks the losing
  copy's reads, they can serve together until the stop time that copy last computed, so one interval
  does not bound the overlap.
- A host that rolls its member back within the unposted window, keeping the answering members from
  seeing what the member signed, can make the member sign a second history over at most that window.
  That is the member's fault, and [fault proofs](#fault-proofs) make it provable.
- A heartbeat proves that the enclave sequences, not that clients are served. A host can keep its
  own turn halted with held heads, through a benchmark-sync hold or a trusted-time halt, until the
  turn ends. A start holds for the benchmark worker's snapshot only when it finds a rollover unpaid,
  or when its next rollover falls before the worker's next snapshot.
- A held head names the newest sequence number that another member confirmed, not the log's tip. A
  trusted-time halt stops the signed stream, so a tip that no member had received by then could
  never be confirmed, and requiring it would promote a member through every such halt.
- A held head can therefore trail the log's tip by the instructions that no member received before
  the hold, at most one interval's worth. Those instructions stay exposed as any unconfirmed
  instruction is, and a hold stamps nothing past them.
- A standby key's registration is sent by the candidate's own account, so a candidate that does not
  send it is not promotable. The registration also stores the blob of the key's ML-DSA-65 key, about
  19.3M gas the candidate pays once per key. The operator nonetheless counts that member's confirmations
  on the key once its enclave has verified the key's attestation.
- The chain learns of a handover only from the taker's first head. A member that the draw or a skip
  named for a turn, took the keys and lands no head leaves the earlier holder named as the key
  holder. The promotion that follows can name the silent member ahead of the members it kept out, and
  records the earlier holder as having held the turn's keys. One head of the silent member that lands
  makes it the key holder, and a promotion then passes it. The member took a turn it was entitled to,
  and the chain cannot observe an off-chain handover, so a take with no head is not counted against it.
- A newest verified head whose release belongs to no candidate leaves the key holder unknown. Skips and
  promotions are then refused with `KeyHolderUnknown`, which a member's liveness caller pages as
  `liveness_key_holder_unknown`, until a member takes the keys, or until the
  timelock approves that release for the candidate whose enclave runs it. Only the timelock can cause
  this, by naming on the vault, while rotation is off, a release it never approved or installed for a
  candidate, whose enclave then keeps the keys into the turns.

## Fault proofs

Anyone can submit to `FaultProof` two signed artefacts of one signer epoch, at one sequence number, that cannot
both be true. A signer epoch is the span in which the vault accepts one signing key. An artefact is one of three
kinds:

- a signed `engine.checkpoint.v3` checkpoint, whether or not it was posted to the vault;
- an `engine.log-head.v1` or `v2` head;
- an `engine.command-origin.seal.v2` command seal.

Two artefacts conflict when they name different state roots, different command prefixes or different seal links. A
checkpoint's prefix is compared with a head's link. A seal is never compared with a prefix. Checkpoints and heads
carry two signatures, ECDSA and ML-DSA-65. `FaultProof` checks both against the epoch's signing key. A seal carries
an ECDSA signature alone, which is checked against the epoch's signing key. A posted checkpoint is submitted in its
signed form, taken from the transaction that posted it. Its evidence therefore stays the same after a strike refuses
it, and after another checkpoint is posted at its sequence number.

**How fast a strike lands.** A strike is one transaction from anyone, and it needs no commitment first. It acts on
checkpoints that are still inside their challenge window and refuses no others. A withdrawal, a distribution claim
and a MONKEY mint prove only against a checkpoint whose window has passed. A strike therefore acts before any
payment against the checkpoints it refuses. The challenge window and the cap on payments against young checkpoints
give watchers the time to submit a proof.

**What a strike does.** The vault refuses the epoch's checkpoints whose window has not passed, together with every
checkpoint after them. It moves its latest checkpoint back to the last one left. Every read of a refused checkpoint
answers as if the checkpoint had never been posted, and the exit never takes one. A strike never moves the vault back
past a checkpoint that a payment proved against, because payments prove only against checkpoints past their window.
The vault's used nonces and claimed totals stop anything from paying twice.

The vault also retires the current signing key in three cases:

- The struck epoch's key is the current signing key.
- The struck epoch's key belongs to an earlier epoch whose address the timelock installed again.
- The strike refused at least one checkpoint.

In the third case, the current signing key's history includes the refused checkpoints. The current epoch began from
the last of them, or it signed checkpoints after them. If the current key signed those sequence numbers again, it
would equivocate itself.

Once the vault retires the key, withdrawals, distribution claims and claim roots pause, and so do MONKEY mints. The
pause lifts when a checkpoint of a later signer epoch has passed its challenge window. Nothing else lifts it.

A strike can also be of an earlier epoch under another key, when none of that epoch's checkpoints is still inside its
window. Such a strike refuses no checkpoint. It neither retires the current key nor pauses payments.

A strike that retires the key marks the current epoch as struck. While rotation is on, `OperatorSchedule.promote()`
is then due at once. It never names the member that `LogHeads.keyHolder` finds holding the key, nor any member that
held an assignment of the current turn, since such a member may have taken the struck key by handover. `FaultProof`
calls it in the same transaction. Anyone can call it again if it could not run. The promotion fixes the vault's latest checkpoint left and
no head of a struck epoch. The vault takes the promotion although its signing key is retired. After the guardian has
retired the signing key, a strike retires nothing further and the vault takes no promotion. The guardian's halt
therefore holds until the timelock acts. A trading server whose signing key such a strike struck still stops taking
client requests, as the checkpoint store records the struck epoch.

`LogHeads.keyHolder` names the member that holds an epoch's signing key. It counts no head of a struck epoch when it
does, so it names the member the epoch began with. No standby key is promotable if it was vouched for under a struck
epoch, by that epoch's signing key or through standby keys vouched for under it. The current epoch counts as struck
once a strike retires its key, so the standby keys vouched for under it are not promotable either. When a struck epoch
vouched for every member's standby key, no member is promotable. The launch's first epoch vouches for every member's
standby key. Withdrawals then stay paused until the timelock's `setSigner` installs the next enclave, after the
timelock's delay.

A member whose standby key a strike made unpromotable pages `standby_key_excluded`. The schedule never registers the
same key twice, so the member's operator restarts it, and the restart seals a new standby key to register.

The trading server whose signing key was retired refuses every client request, as a server frozen for a move does.
It posts no checkpoint, and the vault would refuse any checkpoint it signed. It pages `checkpoint_struck`, keeps
answering reads and the stream, and does not resume trading in that process. The trading server learns of the strike
from the strike's log. It also reads, every few seconds, the vault's record of the signing key that a strike last
retired. A strike whose log the trading server never read therefore still freezes it.

With rotation on, the promoted member starts from its copy of the log. A promotion that follows a strike fixes no
head of the struck epoch. A promotion may fix no head at all after a strike retired the signing key of the epoch
that signed the fixed checkpoint, or of a later epoch. The member then cuts its copy back to that checkpoint. The
cut also drops the commands of a member that an earlier strike promoted, if that member posted no head before it
failed. The struck commands never return. The promoted member's first command then records the rollback, and every
market reopens through its pre-open window. With rotation off, the next enclave's `--new-key` start cuts its copy to
the vault's finalized latest checkpoint in the same way. The trading server reissues unpaid approvals under the new
epoch, and a nonce paid before the strike stays paid.

**What pays.** A proof pays only if both of its artefacts carry both signatures. The proof then pays the whole
self-bond of the member that the artefacts' turn assignments name. A checkpoint or a v2 head signs its turn and its
position in that turn, and the schedule's assignment at that place names one member. An assignment counts only if it
held office under the epoch. That means `LogHeads` accepted a head of the epoch binding the assignment while it was
the turn's current one. An assignment that did not hold office names no one, so whoever signs a forged artefact
cannot void the slash by naming one. The two artefacts must not name two different members.

The prover first calls `FaultProof.commit` with a commitment to both artefacts and a recipient, then calls `strike`
from a later block. The first such proof of an epoch slashes the member's self-bond into `FaultProof` as the epoch's
reward. Each later proof that names the same member, from a recipient whose commitment is earlier, takes the reward
over. The reward stays open to such proofs for one challenge window after the first. Anyone can then call
`FaultProof.settle`, which pays the reward to the recipient with the earliest commitment.

A copier can commit only after it has seen a proof, so its commitment comes after the prover's. The copier therefore
cannot take the reward, even if its strike lands first or the prover's first attempt fails.

These proofs strike and pay nothing:

- a proof that includes a seal;
- a proof whose artefacts name two different members, or name no member, as two v1 heads do;
- a proof that names a member with no self-bond.

**The operator's haircut.** Two `engine.log-head.v2` heads of one assignment that name different digests at one
sequence number can also be submitted to `FaultProof.prove`, which is separate from a strike. It records
`FaultProven` once per assignment, and the engine then cuts the assigned member's operator share by a haircut that
starts at the recorded penalty and falls linearly to nothing over its decay period. The withheld part goes to
stakers.

The trading server mirrors proven faults only from a contract whose `vault()` is the custody vault,
and, once the schedule's governance record names a fault proof contract, only from that one. The
schedule creates its record as it deploys, and the registry's timelock fills it once, with a vote
contract over the schedule and a fault proof contract over its vault. The trading server reads the
record at the newest finalised block, while the registry names the configured schedule there. A
configuration that names another contract stalls the custody watcher before it mirrors anything. Nor does
the trading server record such a contract in its log: it reads the record the same way before it starts,
and refuses to start, and it records the fault proof contract after a voted activation only while the
record it last read names no other.

**What it does not catch.** A strike needs two conflicting signatures. These cases give none:

- A false root over the true history, signed once. No second artefact conflicts with it, so it is a matter for a
  replay dispute.
- A false answer that names the true history.
- Censorship, delay, and an answered instruction left out of the published log.
- A key used only to show clients another history in answers and frames, until answers and frames bind the
  command prefix.
- Artefacts under different signer epochs, such as the history that a promotion discards, and artefacts at no
  shared sequence number.

Known limits:

- A forger that holds the ECDSA key alone can sign a seal. A seal strikes and pauses, as any artefact does, but
  it pays nothing. Whoever holds a signing key can therefore stop payments until the next signing key takes over.
- Whoever holds an epoch's key chooses the member a proof names, among the members that held office under the epoch.
  It can therefore direct a slash at any of those members. By committing to its own proof first, it is also paid that
  member's bond. This needs a key outside an honest enclave, and that key can already sign checkpoints and
  withdrawals. The same holder can void the slash by naming a second member that held office under the epoch, which
  needs such a member to exist.
- A member that holds its own epoch's key can commit to a proof against itself before it forges anything. Its
  commitment is then the earliest, so the reward pays its own self-bond back to it, and the watcher who found the
  fault is paid nothing. The member still loses its qualification until it bonds again, but the slash itself costs
  it nothing. The whole slashed bond goes to the earliest committed prover, whoever that prover is.
- An epoch under which no head binding the assignment reached `LogHeads` while the assignment was
  current names no member, even if the member signed two histories under that epoch. While none
  of the member's heads land, the schedule skips its turn or promotes past it within a few heartbeat
  intervals.
- A forged checkpoint posted on chain under a trading server's signing key stops that server on
  `checkpoint_conflict` before any strike. The trading server holds a root that differs from the vault's at that
  sequence number. Anyone can then submit the strike.
- A strike of the epoch that vouched for every standby key leaves no member promotable, so recovery waits for the
  timelock's delay, with withdrawals paused meanwhile.
- A strike leaves the vault no checkpoint when every checkpoint it held was inside its challenge window, as in the first
  hour after launch. The next signing key's trading server then refuses the struck log, and recovery needs a release
  with new genesis times and a new log, under the timelock's delay. The trades made before the strike are lost, and no
  payment was made against them.
- A new log after such a strike keeps MONKEY emissions only if its genesis is carried, as the launch log's is. Without a
  carried genesis, it cannot record the minter's fixed emission schedule again, and emissions stop until a new minter is
  deployed.
- A member that held the struck key in an earlier turn of the epoch, after the member the epoch began with, can still
  be promoted if an earlier epoch vouched for its standby key.
- A standby key that another standby key vouched for stays promotable after a strike of the epoch in which that other
  key later became the signing key. The vouch was made under an earlier epoch, which the strike leaves. A strike does
  not exclude a standby key that another standby key vouched for before its promotion.
- A schedule that keeps no record, as one deployed before schedules made one does, or whose record
  the timelock has not filled, leaves the configured fault proof contract bound only by its own
  `vault()` answer. A configuration that names a contract answering with the vault then has its
  faults mirrored. Such a configuration must be one the timelock approved or a rotation member's own.
- A fault proven before the log recorded the fault proof contract is credited and cuts nothing.
- The guardian stays a backstop for a failure that no artefact proves, such as a soundness failure in the
  zero-knowledge verifier, since a strike needs two conflicting signatures.

## Challenge bonds

The bond escrow holds the USDC bonds that challenges of a vault's checkpoints post. It takes a bond only from a
dispute contract that the vault it was deployed for names in `isDisputeContract`, and any failure of that call, a
vault not yet deployed among them, is a refusal. The dispute contract takes the bond from its challenger, which
approves only that contract, and the escrow takes it from the dispute contract in full, refusing a token that moves
any other amount, and records the challenger as its payer. Only the dispute contract that posted a bond settles it, and
only once: a won challenge's bond is returned to its payer, a lost one is forfeited whole, and an inconclusive one
forfeits its share, rounded up, and the rest is returned. The same dispute contract then pays the forfeit to the
dispute's winners, never more than that bond forfeited, so one dispute's bond never pays another dispute's winners.
Each return and payment is credited to its recipient, and anyone may pay a credit out, always to its recipient. The
escrow has no owner and no reserve, and holds only bonds: a dispute's winners are paid from its losing bond and from
the stake it slashes through the staking contract, which sends the MONKEY to the dispute's recipient directly.

Each kind of dispute, availability, price and replay, has a base bond fixed at deployment. The bond in force is the
base bond times a multiplier for that kind, shared by every challenger. A challenge posts the bond in force when it
opens and keeps that amount. When it is lost or inconclusive, the multiplier becomes twice the one it was posted at,
unless the multiplier in force is already higher, and its 30-day halving period restarts, whatever level the bond was
posted at; the multiplier halves after each 30 days with no lost or inconclusive challenge. So each doubling takes a
bond forfeited at the level below it: challenges opened together raise it once, not once each, and a challenger that
keeps losing pays twice as much each time, whatever addresses it uses. The bond reaches at most eight times its base.
The cap and the halving period are fixed at deployment.

Known limits:

- A challenger's approval of a dispute contract lets that contract take up to the approved amount, so a challenger
  should approve only the bond it posts.
- A bond whose dispute contract never settles it, and a forfeit that it never pays out, stay in the escrow: nothing
  else can move them.
- Whoever loses challenges raises the bond that every challenger of that kind pays, for 30 days a doubling. Raising it
  k times costs at least the forfeits of k challenges, one at each bond from the base to 2^(k-1) times it. Any lost or
  inconclusive challenge holds the multiplier for another 30 days, so holding it costs one such loss every 30 days;
  since a challenge settles within about a day of opening, that is a bond posted at about the level in force.
- The escrow trusts each dispute contract its vault names to settle and pay by its own rules, including a contract the
  timelock adds after deployment.
- The multiplier stops doubling at the cap the escrow was deployed with, eight times the base bond, past which a
  challenger's losses hold the bond there but no longer raise it.

## The log watcher

`engine watch` runs outside any enclave, holds no key of the operator's, and sends no transaction.
It follows the operator in effect's signed stream and public archive into a copy of the log, as a
standby does: a frame verifies under the enclave the vault names, with its ML-DSA chain points under
the key whose id the watcher's config names, and each command must carry the enclave's seal and
extend the copy's seal chain before the copy takes it. It replays each entry before the copy takes
it, reads the checkpoint store's `CheckpointPosted` events and the `LogHeads` contract's head
through three or more RPC providers as a strict-majority quorum, and compares each posted root with
the root its replay reaches at that seq, and each posted head with the copy's cumulative command
prefix there. It also compares every field the checkpoint store holds for a posted checkpoint with
the copy's checkpoint entry at that sequence number, and pages Critical `watch_checkpoint_mismatch`,
naming the sequence number and the field, where they differ, or where the copy has read past that
sequence number and the log holds no v3 checkpoint for one posted in the vault's current signer
epoch. A promotion can leave the outgoing key's last checkpoint with no entry, so one of an ended
epoch only logs a warning. It pages Critical `watch_root_mismatch` and `watch_head_mismatch` where
they differ, and Warning `watch_log_missing` where a posting names commands the copy cannot get. A
posted head it does not hold whose ML-DSA half does not verify under the vault signer's key pages
Critical `watch_head_forged` instead, as the enclave's ECDSA key signed it alone. It keeps every
signed head the stream carried.

A watcher that is running therefore notices a checkpoint the vault accepted that the published log does not
produce, whoever signed it, without anyone replaying the log by hand. It pages on a log that does not replay to
its own checkpoints (`watch_replay_refused`) and on an operator whose log stops extending its copy
(`operator_log_rollback`).

Known limits:

- It only pages. It proves nothing on chain and starts no challenge, so a page is as fast as the person who
  reads it: the guardian's pause and retirement are the only response today.
- A page needs a watcher that is running, a copy that has the log, and providers that tell the truth. A
  majority of the configured providers that lie about the chain, or a copy fed only by an operator that
  withholds its log, makes the watcher miss a fault: a copy that cannot get the commands raises only the
  Warning `watch_log_missing`, after `log_grace`.
- A history that the signing key publishes and that replays to its own roots is a log like any other: the
  watcher replays it and finds nothing to compare it with. Whether its inputs, prices and mirrored events
  are the world's is for the checks the later parts of the watchers' design add.
- It compares each posted checkpoint with the replay at the checkpoint's own seq, using the log's checkpoint
  entry or the root the replica takes as it passes the seq. A seq the replay has passed with no entry, and that
  the watcher was not asked for in time, shows no root, and pages `watch_root_mismatch` naming that.
- It checks the latest head `LogHeads` holds at each poll, and heads the stream carries. A head the copy has
  passed by more than 65,536 commands is no longer retained and is not checked.
- It does not check the mirrored events' counters, the venue prices, or a signed answer or frame, and it keeps
  only the signed heads.
- Every start replays the whole copy, which takes hours at a month of launch flow, and the data directory holds
  the copy on the host that runs it: a host that alters the copy changes what the watcher replays only after a
  start, since a start replays the copy it holds, and an alteration the seal chain does not continue is
  refused.

## Parameter votes

While votes govern, the governed parameters, listings, the toxicity score's weighting, closing
spread cap adoptions, corporate actions and protocol activation change only by a proposal that the
rotation set passes on the `ParameterVote` contract, with more than two thirds of its snapshotted
weight. So does the access policy, which a vote can record only in a log that holds none. The engine
mirrors passed proposals from finalised events, and refuses the operator's own instructions for
them, including its notices. The trading server mirrors them only from a vote contract whose
`schedule()` is the configured schedule, and, once the schedule's governance record names a vote
contract, only from that one, as [Fault proofs](#fault-proofs) describes for the fault proof
contract. `GET /v1/operators` marks the open proposals unavailable while the configured vote contract
is not the one the record names.
The vote contract itself takes proposals and votes only while the registry names its schedule, so once the
timelock moves the registry to another schedule the old vote contract takes none.
A vote is weighed by the weight its set snapshotted, so the constructor refuses a window longer than the staking
cooldown: no member can unstake, withdraw and still vote on a proposal that is open.

Votes govern only while a rotation set with members is in effect, since only its members can
propose. From rotation's start until the first set takes effect, and while an empty set is in
effect, the operator keeps its bounded instructions. A drawn turn keeps votes governing from its
boundary until an installation. Each mirrored staking frontier carries the registry's turn state at
that finalised block, read through the custody quorum, including a drawn turn that has yet to start.

The vote contract carries no limits. The engine holds each voted change to each field's validation
and to these bounds:

- the close-out level within 50% either side of its launch value;
- closing spread caps lowered only, and kept at or above the market's launch closing charge;
- each spread band between its launch rate and twice that rate, each margin rate at or above its
  launch rate, and no stress level's size multiplier below 1x;
- each toxicity score tier within 50% either side of its launch value, with the markout floors
  fixed;
- the base profit fee between its launch value and 50% above it, and the fee curve at or above its
  launch curve at every holding time, reaching its base rate within 30 minutes at most;
- the launch volume tiers, with no threshold or day divisor below its launch value, no best-price
  share above it, and each tier's spread between its launch spread and twice it;
- each launch house loss threshold kept at its level or above, and at most its launch value;
- each tier's margin floor at or above its launch value;
- each tier's order limit and request rate named, and at or below its launch value where the launch
  values set one;
- each tier's fee discount, financing discount and emissions boost at or below its launch value;
- loosened price rules within the launch rules, and corporate bounds no looser than their launch
  values;
- a corporate action within those bounds, except for the limit on a dividend's share of the
  reference price and the notice for a split;
- each market's minimum take profit and stop loss distance between its launch value and twice it.

Known limits:

- No other range applies. Members holding more than two thirds of the weight can therefore set any
  other parameter to any valid value after seven days' notice. A normal change applies only to the
  parameters or market it passed on.
- A fast-path proposal applies at once, but only as a restriction that moves fields towards lower
  risk. It lapses at the recorded lifetime, at most seven days, although another fast-path vote for
  the same instruction renews it.
- A fast-path margin raise is bounded only by each band's validation. It can therefore close out
  leveraged positions at once, with no notice.
- The trading server sequences a normal change once its notice has run, so a host that withholds
  instructions can delay the change as it delays any instruction.
- A voted access policy that a member's configuration does not name stops that member's trading
  server from starting on the log. Every member therefore moves to a release whose configuration
  names the policy before it is proposed, as for an instruction that a release added.
- In a log that holds rotation sets when votes first govern by set, rotation counts as on until the
  first mirrored staking frontier.
- A schedule that keeps no record, or whose record the timelock has not filled, leaves the configured
  vote contract bound only by its own `schedule()` answer, as for the fault proof contract.

## Development settings

The development settings exist for local testing, and make no security claims of their own. They are
the mock enclave, mock custody and mock prices; `POST /v1/dev/deposit`, which the trading server
serves only with mock custody; and the browser verifier's `verifyMockAttestation`, which reads a
mock attestation and reports it as one. A weakness in them is in scope when a production
configuration can reach it, or when whoever runs an attested enclave can switch them on.

A production configuration uses hardware attestation, on-chain custody, live prices and signed
requests. A `production` build refuses every mock provider. Every request that acts for an account
requires its signature, whatever the providers. The development configurations name a published
signer for the mock enclave, which real attestation refuses, and
[`config/test-keys.toml`](../config/test-keys.toml) lists every key whose private key the repository
publishes, including the development operator's ML-DSA-65 key. A trading server whose enclave is
not the mock refuses each of them as its operator key or screening source.

