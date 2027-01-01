<!-- prose-check -->
# Access source and eligibility

This page describes how the trading server screens accounts before they trade, and the screening
source that it asks. The source is a service that returns signed decisions about accounts, and about
the network addresses that their requests come from.

This page has these sections:

- [Source configuration](#source-configuration)
- [Request and response contract](#request-and-response-contract)
- [Reused decisions](#reused-decisions)
- [Signed declarations and refusals](#signed-declarations-and-refusals)
- [Pending retries, holds, reconciliation and monitoring](#pending-retries-holds-reconciliation-and-monitoring)
- [Screening slots and admission budgets](#screening-slots-and-admission-budgets)
- [Promotion and rollback](#promotion-and-rollback)

The engine is the part of the trading server that applies the trading rules. The trading server
records each instruction that it processes as a command in a public log, which anyone can replay.
The host is the machine that the trading server runs on, which controls its clock, disk and network.

Under protocol version V24 and later, a trading account signs a professional or eligible-client
declaration before the engine credits its first deposit or accepts an order. The
[version list](../crates/core/src/protocol/versions.rs) describes each protocol version.

A new account may deposit before it declares. The deposit stays pending until the account records a
declaration, and the engine then credits the deposit to the account. A confirmed sanction holds the
deposit instead.

Declarations, orders, withdrawals and withdrawal reissue requests each require a fresh screening
decision about the account and the client's peer, the network address that the request came from.
The trading server rejects the request in these cases:

- the peer is in the United States or a sanctioned jurisdiction;
- the account is sanctioned;
- a classification is unknown or unavailable.

The vault is the contract that holds deposited tokens. The custody adapter is the part of the
trading server that reads the vault's deposit events. A direct call to the vault can transfer
tokens, so the custody adapter applies these checks before the engine credits a deposit.

The house is the account that takes the other side of every trade. Pending and held funds never
enter trading balances or the house's net asset value (NAV).

The enclave is the confidential virtual machine that the trading server runs in. A development build
may run on a mock enclave, which simulates one.

`./scripts/dev-access-enforcement.sh` runs a self-contained test of access screening on Anvil, a
local test chain. It configures a signed, loopback-only synthetic source, and submits declarations.
It fills signed orders, and tests API rejections, direct `depositFor` funding and contract-wallet
funding.

It then restarts with the custody cursor removed. The custody cursor is the custody adapter's record
of how far it has read the vault's events.

The synthetic source maps test accounts to classifications, and does not perform production
geolocation.

## Source configuration

Add one `[access]` section to the trading server's TOML configuration:

```toml
[access]
source = "<screening authority's EVM address>"
endpoint = "<authenticated HTTPS endpoint>"
timeout = "2s"
max_age = "30s"
max_response_bytes = 4096
max_in_flight = 8
max_in_flight_per_account = 2
max_in_flight_per_client = 4
reserved_in_flight = 2
```

`max_age` is the freshness limit, the greatest age that a decision may have when the engine checks
it. `max_response_bytes` limits the size of the source's answer. The durations and concurrency
limits above are examples for local testing. Select production limits with the approved source.

- An endpoint URL that carries a credential is redacted, and is never recorded in the public log.
- TLS uses compiled roots, and proxies and redirects are disabled.
- Plain HTTP is allowed only on literal loopback addresses, with the mock enclave.
- On a real enclave, the trading server rejects the repository's published test keys as screening
  authorities.

On a log with no screening policy recorded, a configuration without the section gets no screening
decisions. The engine then rejects every action that needs one, and deposits stay pending.

The public log records the source's signing key and the freshness limit once, as the screening
policy. A later configuration must match them. If it removes the section or changes either value,
the trading server does not start.
It stops before it repairs its account history index, and before it appends anything to the log.

Replacing an endpoint cannot replace its recorded signing authority. A log with no policy recorded
records the first policy that it is configured with. Rotating the source's signing key, or changing
the freshness limit, therefore needs a fresh log.

The enclave's attestation is a report, signed by the processor, of the code and configuration that
it runs. The attestation binds the configuration file, because its report data commits to the file's
SHA-256. `engine verify-attestation` accepts only a hash that the release manifest lists.

Before relying on the screening settings, read them from the published configuration file whose
hash the verified attestation names.

## Request and response contract

The trading server sends one JSON POST to the source for each call. A call for an API action names
the account and the client's address, and carries no `request_hash`:

```json
{
  "account": "<account address>",
  "payer": null,
  "peer": "<actual API socket peer IP>"
}
```

A call for a deposit names the deposit's digest, its beneficiary and its funding address:

```json
{
  "request_hash": "<32-byte hex digest>",
  "account": "<beneficiary address, or null for house funding>",
  "payer": "<actual funding address>",
  "peer": null
}
```

The source returns a `Screening` object from `engine_core::access`, with exactly these fields:

| Field | Meaning |
| --- | --- |
| `source` | The recorded screening authority's address |
| `request_hash` | A deposit's exact digest from the query. It is absent for an API action, whose query names none. |
| `observed_at` | Milliseconds since the Unix epoch. It is the decision time of the oldest classification behind the answer. |
| `account`, `payer` | The exact subjects from the query, including nulls |
| `jurisdiction` | `allowed`, `united_states`, `sanctioned` or `unknown` |
| `account_status`, `payer_status` | Each `clear`, `sanctioned` or `unknown` |
| `signature` | The authority's 65-byte EIP-712 signature, in hex, with a recovery byte of 27 or 28 |

`observed_at` measures the evidence's freshness, not the time of retrieval. The source must not
refresh it by fetching an old decision again.

Besides its other checks, the engine rejects evidence whose time is out of range. It compares
`observed_at` with the command's timestamp, the time that the trading server gives a command as it
records it in the log. The engine rejects evidence in either of these cases:

- `observed_at` is more than one second after the command's timestamp (`MAX_EVIDENCE_LEAD_MS`).
  Evidence may lead by up to one second, because the host clock that gives commands their
  timestamps may lag the source's clock. Venue quotes get the same lead.
- The evidence is older than the recorded limit at the command's timestamp, including the time spent
  waiting in queues.

The engine checks each result that the action needs independently:

- Custody checks the payer's and the beneficiary's sanctions.
- API orders, withdrawals and withdrawal reissue requests check the account's sanctions, and the
  actual peer's jurisdiction.

`Forwarded` and `X-Forwarded-For` headers cannot change that peer. A pass-through proxy may be
configured in `[api.proxy_protocol]`. A connection from the proxy's ranges then carries a PROXY
protocol v2 header, and the peer is the client address in that header. The query's `peer` field
carries that address. A proxy still needs a separate, authenticated trust model before it can supply
geography.

The socket peer itself comes from the host's network. A relay or NAT on the host can rewrite it to
an allowed address. Jurisdiction screening therefore cannot establish a client's jurisdiction
against a host that rewrites the peer. Binding the screening to an assertion that the host cannot
alter is a promotion requirement, one of the things that screening needs before it runs in
production.

Use `engine_core::eip712::screening_hash` to sign the response. The type is
`AccessScreening(string decision)`, under the recorded deployment domain. The domain has these
fields:

- the name, `monkeytrading`;
- the version, `1`;
- the custody chain id;
- the vault's address.

`decision` is canonical compact JSON, with its fields in this order:

1. `source`
2. `request_hash`
3. `observed_at`
4. `account`
5. `payer`
6. `jurisdiction`
7. `account_status`
8. `payer_status`

It excludes `signature`. An API action's decision leaves out `request_hash` entirely, so a decision
for a deposit can never be read as one for an account, or the reverse.

A deposit's request hash binds the full deposit input, including its chain reference, amount and
funding address. An API action's decision binds the account, and the source screens the peer that
its query names.

`crates/core/tests/fixtures/access-eip712.json` holds signing test vectors, generated apart from the
engine. They give one decision of each form and a signed declaration request for each class, with
the test key that signs them.

Each key that signs for an account has a nonce, a counter that each of its signed requests uses
once.

The engine also accepts, for one action, a decision that names the digest of that signed action,
including its nonce and expiry. A log under protocol versions up to V84 accepts only that form. On
such a log, the trading server queries the source that way, and keeps no decision. It starts keeping
decisions once the log runs under protocol version V85 or later.

## Reused decisions

Under protocol version V85 and later, the trading server keeps the latest verified decision for each
pair of an account and a client. IPv6 addresses that share a /64 prefix count as one client, as the
API's limits count them. The server attaches the decision to each of that pair's requests while the
decision is fresh, so those requests make no call to the source. The requests are these:

- declarations;
- orders, and requests to close positions;
- take-profit and stop-loss requests;
- withdrawals and payout reissues.

The server keeps a decision only when all of these hold:

- the recorded source signed it, under the recorded domain;
- it names the account, with no payer and no `request_hash`;
- its `observed_at` is no more than one second ahead of the server's clock.

The server attaches a decision only while at least a tenth of the freshness limit remains. Under a
30-second limit, that is while the decision is at most 27 seconds old. The engine's check at the
command's timestamp therefore finds it fresh.

A decision that rejects the account is kept and attached in the same way until it runs out. A
rejected account therefore does not make the server call the source on each request. A newer
decision replaces an older one, never the reverse.

The server refreshes a decision in the background for a pair that sent a request within the last
freshness limit, such as the last 30 seconds. It refreshes early enough for two attempts before the
decision stops being attached. Each attempt allows `access.timeout`, plus one turn of the refresh
loop.

The loop turns once every twentieth of the freshness limit, between 50 ms and 1 second. The server
refreshes no sooner than halfway between the decision's arrival and the time that it stops being
attached.

A trader who keeps sending requests therefore does not wait for the source. With a 30-second limit
and a 2-second timeout, a decision observed as it arrives is refreshed 21 seconds later. A refresh
may fail, or find no free screening slot. The server then tries it again on the loop's next turn,
while the decision can still be attached.

A screening slot is room for one call to the source at a time, and the reserve is a set of slots
kept for requests that can reduce risk.
[Screening slots and admission budgets](#screening-slots-and-admission-budgets) describes both.
Refreshes hold at most half the slots outside the reserve, and never the last of them. An order
therefore always finds a slot, whatever declarations and refreshes hold.

A pair with no fresh decision waits for the source. A failed or unverified answer is attached as it
is, for the engine to reject, and is not kept. A request from a pair that sends nothing else within
the freshness limit therefore costs two calls. One is the call that it waits for. The other is the
refresh made while the pair still counts as active.

The server keeps decisions for at most 50,000 pairs. Past that, a new pair waits for the source on
each request. The decisions live in memory only, so a restart begins with none.

The source contract is a gateway interface, not a chosen commercial provider or a legal list of
countries. These remain promotion requirements:

- selecting the data sources and the jurisdiction classifications;
- the freshness policy;
- the signing authority and the credentials;
- obtaining counsel's launch sign-off.

## Signed declarations and refusals

To declare, POST `/v1/eligibility` with `account`, `class` (`professional` or `eligible_client`) and
the mandatory `auth`. `auth` is the request's signature, with its nonce and expiry. The exact signed
statement is "I attest that I am a professional client." or "I attest that I am an eligible client."
It adds no further claim of qualification.

Use the recorded EIP-712 deployment domain, the account's nonce and an expiry. Declarations require
signatures, even in development logs that recorded unsigned client authentication. Under protocol
version V24 and later, the other client actions also require signatures. Cancellation remains
available, with no restriction by geography.

`engine-core`'s `sign_request` example takes `eligibility` with the unsigned JSON body. Read the
next nonce at `/v1/accounts/{address}/nonce`, and the recorded class at
`/v1/accounts/{address}/eligibility`. Both answer for a wallet that the engine has never credited.

Eligibility is separate from the state of a funded account, and a wallet can declare before it
deposits anything. For a never-credited account, the API admits a declaration only when the engine
could record it. The account must not have declared yet, and the declaration's expiry must be at
most five minutes ahead.

The API screens a declaration as it screens an order, with the account and the transport peer. The
engine records the declaration only on verified, fresh, allowed and clear evidence.

A declaration from the United States or a sanctioned jurisdiction is rejected. So is one with
unknown, unavailable, stale, mismatched or forged evidence. The public log records the rejection
with its reason (`eligibility_rejected`), and the declaration uses its nonce.

Any deposit for the account stays pending. If the background worker that re-screens pending deposits
finds a confirmed sanction, it holds the deposit instead, as
[Pending retries, holds, reconciliation and monitoring](#pending-retries-holds-reconciliation-and-monitoring)
describes.

The account may declare again. Each attempt counts against the account's request rate. Unless the
account has a pending deposit, each attempt also counts against its client's share of fresh-account
admissions, and against the budget that all clients share.
[Screening slots and admission budgets](#screening-slots-and-admission-budgets) describes both.

A deposit made after a recorded declaration is credited to the account at its first screening. A
deposit made without a declaration stays pending. The next retry after a recorded declaration
credits it to the account, so a missing declaration never strands funds sent straight to the vault.
A confirmed sanction holds the deposit instead.

A session key is a short-lived key, registered by the account's wallet, that signs orders and
cancellations for the account on its own nonce sequence.

Once it has declared, a never-credited account may also sign `POST` and `DELETE /v1/session-keys`,
so that a wallet finishes its setup and deposits last. These requests are not screened again,
because the declaration is where the account and its client are screened. A request without a
declaration is rejected with 403, and is never recorded in the log.

A session key registered this way cannot act until a deposit credits the account, and every order
that it signs is screened as usual.

The trading server records a policy rejection in the log, and makes it durable, before the API
returns the rejection event. The rejection uses the nonce of the key that signed the request, which
prevents a replay from the public log after conditions change. Invalid authentication, stale API
nonces, rate limits and transport failures are not recorded in the log as an action of the account.

A never-credited account may sign only these requests:

- a declaration;
- once it has declared, its session-key registrations and revocations.

The account's other requests are rejected with 403, and are never recorded in the log. So are the
orders, cancellations and withdrawals that a session key signs for it. A session key's signature on
a declaration or a key request is rejected with 401.

Under EVM custody, an otherwise allowed withdrawal receives `payout_unavailable` in these cases, and
no collateral is debited:

- the trading server has no `[checkpoints]` section, which configures how it posts checkpoints;
- custody's reconciliation gate admits no withdrawals.

The gate closes, for example, while collateral is unreconciled. It also closes while the vault halts
claims. A
checkpoint is the trading server's signed commitment to its state root, a fingerprint of its whole
state, which it posts on chain.

Screening at placement covers a working limit or stop order until it fills or is cancelled. The
order is not screened again when it triggers. An order placed under protocol versions up to V23 was
admitted under that version's rules, and is not screened again when it triggers either. Liquidation
and client cancellation remain available.

In answer to a withdrawal reissue request
(`POST /v1/accounts/{address}/withdrawals/{nonce}/reissue`), the trading server signs a new
authorization for an approved payout, without a command in the log. The trading server therefore
judges the reissue request's screening decision at its trusted time, and does not record that
decision in the log.

Trusted time is the clock that the trading server checks against public time servers.

A rejected reissue gets a `403` that carries the same screening reason that a withdrawal would get.
The approved amount stays deducted from the account, and its payout stays unpaid and held. The
account may ask again once screening clears it.

After the signing key is replaced, the trading server reissues, without screening, only the
withdrawal authorizations that are still usable. An expired authorization is reissued only when its
account sends a reissue request, which is screened.

## Pending retries, holds, reconciliation and monitoring

A sanctioned payer cannot fund an innocent beneficiary through `depositFor`, or fund the house. The
current vault's `Deposited` event names the payer, the authenticated caller that funded the vault.
That caller may be a contract wallet. The outer transaction's sender is not used.

A legacy vault's deposit events, also named `Deposited`, name no payer, so they cannot be screened.
Under V24 and later, they are held with the reason `payer_missing`. The same custody reference
cannot be both credited and held.

**A confirmed sanction of the account or payer, or a missing payer, places the deposit in a
permanent hold, which has no automatic release.** Every other rejection is curable, so the deposit
stays uncredited and durably pending. These are the curable cases:

- the account has not declared yet;
- the source classifies the account or the payer as unknown;
- the source gives no verified decision, because it is unavailable or unconfigured;
- the source's evidence is malformed, not signed by the recorded authority, stale, or about another
  request.

`GET /v1/access/pending/{chain_ref}` exposes a pending deposit's immutable funding input.

A separate, supervised worker screens pending deposits. Every five seconds, it takes a turn that
screens at most eight, in a fair circular scan. It skips deposits whose account has not declared. A
screening that fails, or that still classifies a subject as unknown, changes nothing, and is not
recorded in the log.

Every twelfth turn, the worker also re-screens up to eight deposits whose account has not declared.
That is about once a minute while turns run every five seconds, and less often while the wait has
grown. It holds any of them with a confirmed sanction, and leaves the others pending.

When a retry recorded in the log carries evidence that still fails verification, the turn ends and
the wait doubles, up to five minutes. The wait goes back to five seconds after a turn in which no
recorded retry leaves its deposit pending.

The engine indexes pending deposits by beneficiary, and keeps the retryable ones in an ordered set
of their own. Neither a turn nor a declaration therefore scans the backlog. Each HTTP call keeps the
configured deadline and size limits.

The custody cursor can advance once the pending command is durable in the log, and its progress is
independent of the retries' IO. Both mock and EVM custody resume this work from the public log after
a restart or a loss of the custody cursor.

Verified clear evidence for a declared account credits the deposit once. A confirmed sanction moves
the deposit into the permanent hold.

`GET /v1/access/holds/{chain_ref}` exposes one hold's funding input and reason. The corresponding
command in the log carries its signed screening evidence. If the source failed, the command carries
one of a fixed set of failure categories instead, with no detail of the transport error. No raw IP
address, endpoint, credential or raw provider response enters the public log.

A replay of the log processes its commands again. It rebuilds holds and declarations, and checks the
same source proofs and state roots.

Checkpoint reconciliation compares the vault's collateral and deposit count with the engine's
records. It reserves the collateral of pending and held deposits, which the vault's deposit count
includes. That collateral stays outside trading cash and the house's NAV. A lost custody cursor, a
restart of the process and a later clear decision from the source cannot release sanctioned funds.

There is no release or refund command. Handling that counsel directs needs an approved
implementation of its own. Keep the public log and the custody cursor for investigation.

A plain token transfer to the vault has no vault deposit event. Reconciliation sees it as
unexplained collateral, rather than as a deposit that it can attribute.

These metrics and alerts report screening:

- `engine_access_pending_deposits` reports the current durable backlog, including after recovery. A
  successful retry moves reserves into cash or a hold, without counting the vault deposit again.
- `access_deposit_held` is a Critical operator alert.
- `access_source_failed` is a Warning that resolves once verified, fresh evidence from the source is
  available.
- `access_deposit_retry_failed` is a Warning, raised while a retry turn's screening fails or its
  evidence does not verify. The next turn that does not fail resolves it.
- The rejection counters include `eligibility_rejected` and `deposit_held` in
  `engine_rejections_total`. API policy reasons appear under `reason="access"`. Use the public event
  for the exact reason.

## Screening slots and admission budgets

API screening has bounded concurrency, and custody keeps its own bounded screening capacity for
ingestion and retries.

The API's `access.max_in_flight` screening slots limit the calls that the trading server makes to
the source. A request with no fresh decision holds one slot while the source answers, and so does
each refresh. A request with a fresh decision takes none.

One account's calls hold at most `access.max_in_flight_per_account` of the slots, including those of
its session keys and its refreshes. One client's calls hold at most
`access.max_in_flight_per_client`, and IPv6 addresses that share a /64 prefix count as one client.

A request past its share reaches the log with a failed screening, which the engine rejects. A copy of
a signed request that is still being screened gets 409 `the same request is already being screened`,
and takes no slot.

`access.reserved_in_flight` of the slots are kept for requests that can reduce risk. These requests
qualify:

- a reduce-only order, or a take-profit and stop-loss request, in a market where the API's copy of
  the engine state shows that the account holds a position;
- a request to close all positions that names at least one such market;
- a withdrawal, while that copy shows that the account has withdrawable cash;
- a reissue of a payout that the trading server holds unpaid.

Such a request may take any free slot, including one of the reserve's, but an account holds at most
one of the reserved slots at a time. Every other request takes only the slots outside the reserve,
and so does every refresh. A reduce-only order from an account with no position in its market is
one of those other requests.

When no slot that a request may take is free, the request reaches the log with a failed screening.
The engine rejects it with the access reason `screening_capacity`, and the rejection uses its nonce.
While requests find no slot, `api_screening_slots_full` is a Warning raised at most once a minute.

Declarations hold at most half the slots, rounded up. The reserve must be below half the slots,
rounded down. However many declarations arrive, orders therefore keep a slot, and
`access.max_in_flight` must be at least 2 for that to hold.

A declaration that would take declarations past half the slots reaches the log with a failed
screening in the same way. While declarations find no slot, `api_declaration_slots_full` is a
Warning raised at most once a minute.

A production build rejects these settings:

- fewer than 68 slots for each second of `access.timeout`, which is 136 at 2 seconds. That many
  slots hold ten times the rate of screened requests expected at launch, each for the whole timeout;
- a share above 2 per account or 4 per client;
- a reserve below 2.

A declaration or session-key request from a never-credited account takes one token from its client's
share, `api.fresh_accounts.per_client`. It also takes one from a budget that all clients share,
`api.fresh_accounts.shared`.

Both are token buckets. Each admitted request takes one token from a bucket. A bucket refills at its
rate, in tokens a minute, and its burst is the most tokens that it can hold. The buckets are
separate from `api.per_ip` and `api.per_account`, so tightening the fresh-account budgets changes
nothing for credited traders. Because a share is counted per minute, the rate that it allows can be
below one request a second.

Loading the configuration rejects a share whose rate or burst is not below the shared budget's.
Fresh signing keys cannot multiply the budget, and no one client can take all of it.

These requests are rejected before they take a token, each as a short refusal record:

- a key request before the declaration;
- a request with a nonce ahead of the next.

A request on a nonce that has been used is rejected with nothing logged, since the log's own nonces
prove the refusal.

A second declaration, or one with an expiry that has passed or is too far ahead, takes its tokens.
It reaches the log, and the engine rejects it, using its nonce. So does a declaration that finds no
screening slot. These budgets, and the refusal allowance of accounts that have never been credited,
are the only limits on what a wallet can add for free:

- Each admitted request adds one log command and one history index row. A declaration also makes at
  most two calls to the source. They are the call that it waits for, and the refresh of its decision
  while the wallet still counts as active, as [Reused decisions](#reused-decisions) describes.
- A wallet's first declaration adds two state entries, in `eligibility` and `request_nonces`. Its
  first registration adds two, in `session_keys` and `request_nonces`. Its entry for the key in
  `request_nonces` is kept permanently, so that a pruned key keeps its replay protection. Each later
  registration of a new address adds one.
- All clients together therefore add at most `shared.per_minute` x 1,440 commands a day, plus the
  burst. They add at most twice that in state entries, which wallets reach when each declares and
  registers once. Declarations alone make at most twice as many calls to the source as there are
  commands.
- One client adds at most `per_client.per_minute` x 1,440 commands a day, plus its burst.
- Short refusal records from accounts that have never been credited add at most 1 a second, with a
  burst of 60. That is at most 86,460 records a day, which add no state entries.

When it loads the configuration, a production build rejects a budget whose rate or burst is above
its production ceiling. It therefore rejects the development configurations' budgets. Rates are
requests a minute:

| Budget | Production ceiling | Development configurations |
| --- | --- | --- |
| `api.fresh_accounts.shared` | 60 a minute, burst 120 | 3,000 a minute, burst 100 |
| `api.fresh_accounts.per_client` | 12 a minute, burst 6 | 600 a minute, burst 20 |

At the production values, all clients together add at most 86,520 commands a day. At the measured
1,265 bytes a declaration and 896 a registration, that is about 93 MB of log when 43,260 wallets
each declare and register once. If every command is a declaration, it is about 109 MB.

All clients together also add at most 173,040 state entries, from at most 43,260 wallets that each
declare and register once. They make at most 173,040 calls to the source, when every command is a
declaration. One client adds at most 17,286 commands a day.

Five clients using their whole share use tokens as fast as the shared budget refills, and 20 clients
using their whole burst use up the shared burst. New wallets can then be rejected for as long as
those clients keep going. A request over its client's share is rejected with 429
`too many new wallets are being set up; try again later` and `Retry-After`, and nothing is logged.

A request over the shared budget is logged as a short refusal record, which uses no nonce. The
engine stores a setup budget of its own at the production values. While that budget is empty, the
engine rejects the record with the reason `setup_budget`, and the request gets the same 429. While
the engine's budget still contains a token, the record has no reason, and the request gets 409.
Either way, the request stays valid to send again until its expiry.

A wallet with a pending deposit has paid at least the vault's 10 USDC minimum for it. Its
declaration therefore takes nothing from the client's share or the shared budget. The declaration
still takes these:

- a token from a bucket of the account's own, at the client share's rate;
- a token from a bucket of its client's paid declarations, at the client share's rate;
- a token from a budget that all paid declarations share, at the shared budget's rate;
- a screening slot.

Only the declaration is exempt, and only until one is recorded. A declaration that the engine
rejects, such as one from a restricted region, leaves the wallet undeclared and exempt.

A paid wallet therefore adds at most `per_client.per_minute` x 1,440 declarations a day, plus its
burst. At the production values, that is at most 17,286 declarations a day.

All paid wallets together add at most `shared.per_minute` x 1,440 declarations a day, plus the
burst. At the production values, that is at most 86,520 declarations a day. Each declaration makes
at most two calls to the source. These declarations, and their calls to the source, come on top of
what the unpaid budgets allow.

Each paid wallet costs a deposit of at least 10 USDC, which it recovers once it declares from an
allowed region. When any of the three paid buckets has no token left, a paid wallet gets the same
429, `too many new wallets are being set up; try again later`. Only the budget that all paid
declarations share raises an alert, `api_paid_declaration_budget_full`, a Warning raised at most
once a minute. A paid wallet's session-key requests take from both unpaid budgets.

While the unpaid shared budget is exhausted, a pending deposit's wallet can still declare and be
credited, and credited accounts are unaffected. While the unpaid shared budget stays exhausted,
`api_initial_budget_full` is a Warning raised at most once a minute.

## Promotion and rollback

These are promotion requirements:

- counsel's sign-off, which public launch requires;
- the selection of a provider;
- approved jurisdiction and sanctions classifications;
- the production source's credentials;
- verified freshness of the data.

Supply those inputs through the signed interface. The committed fixtures contain synthetic local
policy. Handle sanctioned collateral only as counsel directs.

Deploy a vault that emits the event carrying the payer before accepting new trader funding under
V24 and later. The vault is immutable, and an existing deployment keeps emitting legacy events.
Changing the vault or the chain changes the recorded signature domain. Such a change requires a
fresh log and an explicitly planned custody transition. The screening code performs no deployment,
migration, release or refund.

V24 activates at a recorded sequence number, on the first start of a build that implements V24.
Earlier commands keep their earlier roots and events, and every historical reference log stays
unchanged byte for byte.

A build that does not implement V24 cannot replay a log that activated it. A rollback requires an
approved plan for the log and custody. A rollback never regenerates reference fixtures or deletes
funded history.
