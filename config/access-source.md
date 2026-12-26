<!-- prose-check -->
# Access source and eligibility

This page describes how the trading server screens accounts before they trade, and the signed
source that it asks. Under protocol version V24 and later, a trading account signs a professional or
eligible-client declaration before the engine credits its first deposit or accepts an order.

A new account deposits first. The deposit waits, pending, until the account records a declaration,
and then credits. Declarations, orders, withdrawals and withdrawal reissue requests each require a
fresh screening decision about the account and the client's peer, the network address that the
request came from.

These are rejected:

- the United States and sanctioned jurisdictions;
- sanctioned accounts;
- unknown or unavailable classifications.

A direct vault call can transfer tokens, so the custody adapter applies these checks before the
engine credits a deposit. Pending and held funds never enter trading balances or the house's net
asset value (NAV).

This page has these sections:

- [Source configuration](#source-configuration)
- [Request and response contract](#request-and-response-contract)
- [Reused decisions](#reused-decisions)
- [Signed declarations and refusals](#signed-declarations-and-refusals)
- [Pending retries, holds, reconciliation and monitoring](#pending-retries-holds-reconciliation-and-monitoring)
- [Promotion and rollback](#promotion-and-rollback)

Run `./scripts/dev-access-enforcement.sh` for the isolated Anvil scenario. It configures a signed,
loopback-only synthetic source, and submits declarations. It fills signed orders, and tests API
rejections, direct `depositFor` funding and contract-wallet funding. It then restarts with the
cursor removed. The fixture maps test accounts to classifications, and does not perform production
geolocation.

## Source configuration

Add one `[access]` section to the node's TOML configuration:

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

The durations and concurrency limits above are examples for local testing. Select production limits
with the approved source.

- An endpoint URL that carries a credential is redacted, and is never recorded in the public log.
- TLS uses compiled roots, and proxies and redirects are disabled.
- Plain HTTP is allowed only on literal loopback addresses, with the mock enclave.
- Real attestation rejects the repository's published test keys as screening authorities.

An absent section leaves the affected actions closed. The public log records the source's signing
key and the freshness limit once. A later configuration must match them, and a mismatch stops the
start before history repair or any append to the log.

Replacing an endpoint cannot replace its recorded signing authority. The first policy may be
recorded when a log that had none is configured. Rotating the source's signing key, or changing the
freshness limit, therefore needs a fresh log.

## Request and response contract

The trading server sends one JSON POST to the source for each call. A call for an API action names
the account and the client's address, and no request:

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
refresh it by fetching an old decision again. The engine rejects evidence in two cases:

- evidence stamped more than one second after the sequenced time (`MAX_EVIDENCE_LEAD_MS`), the same
  lead that venue quotes get, since the host clock that stamps commands may lag the source's;
- evidence older than the recorded limit at the sequenced time, including the time spent waiting in
  queues.

The engine verifies every required disposition independently:

- Custody checks the payer's and the beneficiary's sanctions.
- API orders, withdrawals and withdrawal reissue requests check the account's sanctions, and the
  actual peer's jurisdiction.

`Forwarded` and `X-Forwarded-For` headers cannot change that peer. Behind a configured pass-through
proxy (`[api.proxy_protocol]`), the peer is the client address in the PROXY protocol v2 header of a
connection from the proxy's ranges, and `peer` carries that address. A proxy still needs a separate,
authenticated trust model before it can supply geography.

The socket peer itself comes from the host's network. A relay or NAT on the host can rewrite it to
an allowed address. Jurisdiction screening is therefore not bounded against the host. Binding it to
an assertion that the host cannot alter is a promotion requirement.

Use `engine_core::eip712::screening_hash` to sign the response. The type is
`AccessScreening(string decision)`, under the recorded deployment domain: the name `monkeytrading`,
version `1`, the custody chain id and the vault's address.

`decision` is canonical compact JSON, with its fields in this order: `source`, `request_hash`,
`observed_at`, `account`, `payer`, `jurisdiction`, `account_status`, `payer_status`. It excludes
`signature`. An API action's decision leaves out `request_hash` entirely, so a decision for a
deposit can never be read as one for an account, or the reverse.

A deposit's request hash binds the full deposit input, including its chain reference, amount and
funding address. An API action's decision binds the account, and the source screens the peer that
its query names. The independent wallet vectors, one decision of each form, are in
`crates/core/tests/fixtures/access-eip712.json`.

The engine still accepts, for one action, a decision that names the digest of that signed action,
its nonce and expiry included. A log under protocol versions up to V84 accepts only that form. On
such a log, the trading server queries the source that way, and keeps no decision, until it first
sees the log at V85.

## Reused decisions

Under protocol version V85 and later, the trading server keeps the latest verified decision for each
pair of an account and a client. An IPv6 client is counted by its /64, as the API's limits count it.
The server attaches the decision to each of that pair's requests while the decision is fresh, so
those requests make no call to the source. The requests are these:

- declarations;
- orders and closes;
- take-profit and stop-loss requests;
- withdrawals and payout reissues.

The server keeps a decision only when all of these hold:

- the recorded source signed it, under the recorded domain;
- it names the account, with no payer and no request;
- it is stamped no more than one second ahead of the server's clock.

The server attaches a decision only while a tenth of the freshness limit is left: 27 seconds of a
30-second limit. The engine's check at the sequenced time therefore finds it fresh.

A decision that rejects the account is kept and attached in the same way until it runs out. A
rejected account therefore does not make the server call the source on each request. A newer
decision replaces an older one, never the reverse.

The server refreshes a decision in the background for a pair that sent a request within the last
limit. It refreshes early enough for two attempts before the decision stops being attached. Each
attempt takes `access.timeout` and a turn of the refresh loop, a twentieth of the limit, between 50
ms and 1 second. It refreshes no sooner than halfway through the decision's attachable life.

A trader who keeps sending requests therefore does not wait for the source. With a 30-second limit
and a 2-second timeout, a decision observed as it arrives is refreshed 21 seconds later. A refresh
that fails, or finds no screening slot, is tried again on the next turn while the decision can still
be attached.

Refreshes hold at most half the screening slots outside the reserve, and never the last of them. An
order therefore always finds a slot, whatever declarations and refreshes hold.

A pair with no fresh decision waits for the source. A failed or unverified answer is attached as it
is, for the engine to reject, and is not kept. A request from a pair that sends nothing else within
the limit therefore costs two calls. One is the call that it waits for. The other is the refresh
made while the pair still counts as active.

The server keeps decisions for at most 50,000 pairs. Past that, a new pair waits for the source on
each request. The decisions live in memory only, so a restart begins with none.

The source contract is a gateway interface, not a chosen commercial provider or a legal list of
countries. These remain promotion requirements:

- selecting the data sources and the jurisdiction classifications;
- the freshness policy;
- the signing authority and the credentials;
- obtaining counsel's launch sign-off.

The attestation binds the configuration file: its report data commits to the file's SHA-256, and
`engine verify-attestation` accepts only a hash that the release manifest lists. Before relying on
the screening settings, read them from the published configuration file whose hash the verified
attestation names.

## Signed declarations and refusals

To declare, POST `/v1/eligibility` with `account`, `class` (`professional` or `eligible_client`) and
the mandatory `auth`. The exact signed statement is "I attest that I am a professional client." or
"I attest that I am an eligible client." It adds no further claim of qualification.

Use the recorded EIP-712 deployment domain, the account's nonce and an expiry. Declarations require
signatures, even in development logs that recorded unsigned client authentication. Under protocol
version V24 and later, the other client actions also require signatures. Cancellation remains
available, with no restriction by geography.

`engine-core`'s `sign_request` example takes `eligibility` with the unsigned JSON body. Read the
next nonce at `/v1/accounts/{address}/nonce`, and the recorded class at
`/v1/accounts/{address}/eligibility`. Both answer for a wallet that the engine has never credited.

Eligibility is separate from the state of a funded account, and a wallet can declare before it
deposits anything. For a never-credited account, only a declaration that the engine could record is
admitted. The account has not declared yet, and the expiry is at most five minutes ahead.

The API screens a declaration as it screens an order, with the account and the transport peer. The
engine records the declaration only on verified, fresh, allowed and clear evidence.

A declaration from the United States or a sanctioned jurisdiction is rejected. So is one with
unknown, unavailable, stale, mismatched or forged evidence. The public log records the rejection
with its reason (`eligibility_rejected`), and the declaration uses its nonce. Any deposit for the
account stays pending, and is not retried.

The account may declare again. Each attempt counts against its rate. Unless the account has a
pending deposit, each attempt also counts against its client's share of fresh-account admissions,
and against the shared budget.

A deposit made after a recorded declaration credits at its first screening. A deposit made without
one stays pending, so funds sent straight to the vault are never stuck. The next retry after a
recorded declaration credits it.

Once it has declared, a never-credited account may also sign `POST` and `DELETE /v1/session-keys`,
so that a wallet finishes its setup and deposits last. These requests are not screened again,
because the declaration is where the account and its client are screened. A request without a
declaration is rejected with 403 before the log. A session key registered this way cannot act until
a deposit credits the account, and every order that it signs is screened as usual.

Policy rejections are sequenced and durable before the API returns their rejection events. They use
the authenticated signer's nonce, which prevents a replay from the public log after conditions
change. Invalid authentication, stale API nonces, rate limits and transport failures create no
claimed account action.

A never-credited account may sign only these requests:

- a declaration;
- once it has declared, its session-key registrations and revocations.

The account's other requests are rejected with 403 before the log. So are the orders, cancels and
withdrawals that a session key signs for it. A session key's signature on a declaration or a key
request is rejected with 401.

An otherwise allowed EVM withdrawal receives `payout_unavailable` until on-chain payouts exist, and
no collateral is debited. An unhealthy reconciliation guard also prevents approval.

Screening at placement covers a working limit or stop order until it fills or is cancelled. The
order is not screened again when it triggers. An order placed under protocol versions up to V23 was
admitted under that version's rules, and is settled in the same way. Liquidation and client
cancellation remain available.

A withdrawal reissue request (`POST /v1/accounts/{address}/withdrawals/{nonce}/reissue`) signs an
approved payout again without a command. Its screening is therefore judged at the sequencer's
trusted time, and not logged.

A rejected reissue gets a `403` that carries the access reason, the same reasons that a withdrawal
gets. The approval stays debited, unpaid and held, and the account may ask again once screening
clears it. A signing key rotation, which has no client request to screen, replaces only an
authorization that is still usable.

## Pending retries, holds, reconciliation and monitoring

A sanctioned payer cannot fund an innocent beneficiary through `depositFor`, or fund the house. The
vault's `Deposited` event, which carries the payer, authenticates its caller, contract wallets
included. The outer transaction's sender is not used.

Legacy trader deposit events name no payer, so they cannot be screened. Under V24, they are held
with the reason `payer_missing`. The same custody reference cannot be both credited and held.

Only a confirmed sanction of the account or payer, or a missing payer, holds a deposit for good.
Every other rejection is curable, so the deposit stays uncredited and durably pending. These are the
curable cases:

- the account has not declared yet;
- the source classifies the account or the payer as unknown;
- the source gives no verified decision, because it is unavailable or unconfigured;
- the source's evidence is malformed, not signed by the recorded authority, stale, or about another
  request.

`GET /v1/access/pending/{chain_ref}` exposes a pending deposit's immutable funding input.

A separate, supervised worker screens pending deposits. It screens at most eight per turn, in a fair
circular scan, every five seconds. It skips deposits whose account has not declared. A screening
that fails, or that still classifies a subject as unknown, changes nothing and is not sequenced.

When a sequenced retry's evidence still fails verification, the turn ends and the wait doubles, up
to five minutes. The next turn that leaves no sequenced retry pending resets the wait to five
seconds.

The engine indexes pending deposits by beneficiary, and keeps the retryable ones in an ordered set
of their own. Neither a turn nor a declaration therefore scans the backlog. Each HTTP call keeps the
configured deadline and size limits.

The ingestion cursor can advance once the pending command is durable, and its progress is
independent of the retries' IO. Both mock and EVM custody resume this work from the public log after
a restart or a loss of the cursor.

Verified clear evidence for a declared account credits the deposit once. A confirmed sanction moves
the deposit into a permanent hold, which has no automatic release.

`GET /v1/access/holds/{chain_ref}` exposes one hold's funding input and reason. The corresponding
sequenced command carries its signed screening evidence, or a bounded, typed failure of the source.
No raw IP address, endpoint, credential or raw provider response enters the public log. A replay
rebuilds holds and declarations, and checks the same source proofs and state roots.

Checkpoint reconciliation reserves pending and held collateral, including the vault's deposit count.
That collateral stays outside trading cash and the house's NAV. A lost cursor, a restart of the
process and a later clear decision from the source cannot release sanctioned funds.

There is no release or refund command. Handling that counsel directs needs an approved
implementation of its own. Keep the public log and the cursor for investigation.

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

API screening has bounded concurrency, and custody keeps its own bounded screening capacity for
ingestion and retries.

The API's `access.max_in_flight` screening slots limit the calls that the trading server makes to
the source. A request with no fresh decision holds one slot while the source answers, and so does
each refresh. A request with a fresh decision takes none.

One account's calls hold at most `access.max_in_flight_per_account` of the slots, including those of
its session keys and its refreshes. One client's calls hold at most
`access.max_in_flight_per_client`, an IPv6 client counted by its /64. A request past its share gets
429 with `Retry-After`. A copy of a signed request that is still being screened gets 409
`the same request is already being screened`, and takes no slot.

`access.reserved_in_flight` of the slots are kept for requests that can reduce risk. These requests
qualify:

- a reduce-only order, or a take-profit and stop-loss request, in a market where the API's copy of
  the engine state shows that the account holds a position;
- a close-all that names at least one such market;
- a withdrawal, while that copy shows that the account has withdrawable cash;
- a reissue of a payout that the sequencer holds unpaid.

Such a request may take any free slot, including the reserve's, but an account holds at most one of
the reserved slots at a time. Every other request takes only the rest, as does every refresh. That
includes a reduce-only order from an account with no position in its market.

A request that finds every slot that it may take held gets 503 `screening is at capacity` with
`Retry-After`, and uses no nonce. While this lasts, `api_screening_slots_full` is a Warning raised
at most once a minute.

Declarations hold at most half the slots, rounded up. The reserve must be below half the slots,
rounded down. However many declarations arrive, orders therefore keep a slot, and
`access.max_in_flight` must be at least 2 for that to hold.

A declaration past that limit gets 503 `declaration screening is at capacity` with `Retry-After`,
and uses no nonce. While this lasts, `api_declaration_slots_full` is a Warning raised at most once a
minute.

A production build rejects these settings:

- fewer than 68 slots for each second of `access.timeout`, which is 136 at 2 seconds, enough for ten
  times launch flow's screened requests held for the whole timeout;
- a share above 2 per account or 4 per client;
- a reserve below 2.

A declaration or session-key request from a never-credited account takes one token from its client's
share, `api.fresh_accounts.per_client`. It also takes one from a budget that all clients share,
`api.fresh_accounts.shared`.

Both are token buckets counted per minute, apart from `api.per_ip` and `api.per_account`. Tightening
them therefore changes nothing for credited traders, and a client's share can go below one a second.
Loading the configuration rejects a share whose rate or burst is not below the shared budget's.
Fresh signing keys cannot multiply the budget, and no one client can take all of it.

These are rejected before they take a token: a second declaration, a key request before the
declaration, a stale nonce and a bad expiry. A declaration answered 503 for want of a screening slot
has already spent its tokens. These budgets are the only limit on what a wallet can add for free:

- Each admitted request adds one log command and one history index row. A declaration also makes at
  most two calls to the source. They are the call that it waits for, and the refresh of its decision
  while the wallet still counts as active, as [Reused decisions](#reused-decisions) describes.
- A wallet's first declaration adds two state entries, in `eligibility` and `request_nonces`. Its
  first registration adds two, in `session_keys` and `request_nonces`. The entry for the key stays
  for good, so that a pruned key keeps its replay protection. Each later registration of a new
  address adds one.
- All clients together therefore add at most `shared.per_minute` x 1,440 commands a day, plus the
  burst. They add twice that in state entries, from fresh wallets that each declare and register
  once. Declarations alone make at most twice that many calls to the source.
- One client adds at most `per_client.per_minute` x 1,440 commands a day, plus its burst.

When it loads the configuration, a production build rejects a shared budget above 60 a minute with a
burst of 120. It also rejects a client share above 12 a minute with a burst of 6. It rejects the
development configurations' rates, which are 3,000 a minute with a burst of 100, and 600 with a
burst of 20.

At the production values, all clients together add at most 86,520 commands a day. That is about 93
MB of log, at the measured 1,265 bytes a declaration and 896 a registration. They also add 173,040
state entries and 173,040 calls to the source, from 43,260 wallets that each declare and register
once. One client adds at most 17,286 commands a day.

Five clients at their share take the shared refill, and 20 at their burst empty the shared burst. A
new wallet can then be rejected for as long as they keep going. Anyone rejected sees 429
`too many new wallets are being set up; try again later` with `Retry-After`. The request used no
nonce, so it stays valid to send again until its expiry.

A wallet with a pending deposit has paid at least the vault's 10 USDC minimum for it. Its
declaration therefore takes nothing from the client's share or the shared budget. The declaration
still takes these:

- a token from a bucket of the account's own, at the client share's rate;
- a token from a budget that all paid declarations share, at the shared budget's rate;
- a screening slot.

Only the declaration is exempt, and only until one is recorded. A declaration that the engine
rejects, such as one from a restricted region, leaves the wallet undeclared and exempt.

A paid wallet therefore adds at most `per_client.per_minute` x 1,440 declarations a day, plus its
burst: 17,286 at the production value. All paid wallets together add at most `shared.per_minute` x
1,440, plus the burst: 86,520. Each declaration makes at most two calls to the source, on top of the
unpaid budget's.

Each paid wallet costs a deposit of at least 10 USDC, which it recovers once it declares from an
allowed region. Past that budget, a paid wallet is told to try again later, and
`api_paid_declaration_budget_full` is a Warning raised at most once a minute. A paid wallet's
session-key requests take from both unpaid budgets.

While the shared budget is exhausted, a pending deposit's wallet can still declare and be credited,
and credited accounts are unaffected. While this lasts, `api_initial_budget_full` is a Warning
raised at most once a minute.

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
V24. The vault is immutable, and an existing deployment keeps emitting legacy events. Changing the
vault or the chain changes the recorded signature domain. It requires a fresh log and an explicitly
planned custody transition. This feature performs no deployment, migration, release or refund.

V24 activates at a recorded sequence number, on the first start of a build with V24. Earlier
commands keep their earlier roots and events, and every historical reference log stays unchanged
byte for byte.

A build that does not implement V24 cannot replay a log that activated it. A rollback requires an
approved plan for the log and custody. It does not allow regenerating reference fixtures, or
deleting funded history.
