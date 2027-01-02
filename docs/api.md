<!-- prose-check -->
# API reference

The trading server provides a REST API under `/v1` and a WebSocket stream at `/v1/stream`. This page
describes every route the server serves: the request each one takes, the answer it gives, and the
refusals a client must handle. The [README](../README.md) explains what the server does and how to
run one on your own machine.

- [Conventions](#conventions)
- [Every route](#every-route)
- [Signing requests](#signing-requests)
- [Signed answers](#signed-answers)
- [Wrapped requests](#wrapped-requests)
- [Limits and refusals](#limits-and-refusals)
- [Markets and prices](#markets-and-prices)
- [Accounts](#accounts)
- [Orders and positions](#orders-and-positions)
- [Sub-accounts](#sub-accounts)
- [Funding an account](#funding-an-account)
- [Withdrawals](#withdrawals)
- [MONKEY, distributions and the exit](#monkey-distributions-and-the-exit)
- [Senior notes](#senior-notes)
- [The house and the operator](#the-house-and-the-operator)
- [Attestation and the log archive](#attestation-and-the-log-archive)
- [The stream](#the-stream)
- [Operator routes](#operator-routes)

## Conventions

### Connecting

The server listens on the address that `node.listen` sets, which is `127.0.0.1:8080` in
`config/dev.toml`. Configuration keys and commands call a running trading server a node, as this key
does. The server accepts HTTP/1.1 over TLS 1.3 and nothing else. Every `GET` route also answers
`HEAD`, with the same status and headers and no body.

The server agrees on the X25519MLKEM768 key exchange with a client that offers it. That exchange
combines X25519 with the post-quantum ML-KEM-768. With a client that does not offer it, the server
agrees on X25519, P-256 or P-384.

TLS ends inside the enclave, the confidential virtual machine in which the server runs and whose
memory the host machine can neither read nor alter. The enclave generates the TLS key itself, and
the key never leaves it.

By default the server presents a self-signed certificate for `localhost` and `127.0.0.1`. When the
configuration includes `[api.tls.acme]`, the server presents a certificate for the API's domain from
a public certificate authority, issued for the same key. A production build refuses to start without
that section.

A client that must know it is talking to the enclave pins the TLS key. The enclave's attestation is
a report, signed by the processor, that identifies the code the enclave runs and the keys it holds.
Among those keys is the SHA-256 hash of the TLS certificate's DER-encoded SubjectPublicKeyInfo,
which `GET /v1/attestation` serves as `tls_public_key_sha256`. The following commands pin that hash
with curl and call the health route:

```shell
API=https://127.0.0.1:8080
PIN=$(curl -sk $API/v1/attestation | jq -r '.tls_public_key_sha256[2:]' | xxd -r -p | base64)
curl -s --insecure --pinnedpubkey "sha256//$PIN" $API/v1/health
```

The last command prints `ok`. When the server presents any other key, curl prints nothing and exits
with code 90. The second command reads the hash from the server only to show the form. Against a
live server, take the hash from an attestation that you have verified with
`engine verify-attestation`, as the [README](../README.md) describes.

A browser cannot pin a key, and trusts any certificate that a root in its store has issued. A party
that holds such a certificate can read the traffic, as a proxy that inspects TLS with its own root
does. A client that must keep its requests private from such a party wraps them to the enclave's
encryption key, as [Wrapped requests](#wrapped-requests) describes.

### Terms

The [trading rules](trading-rules.md) explain the trading terms. This page also uses these terms:

- **The house.** The house is the engine's own account, which takes the other side of every trade.
- **Margin.** Margin is the collateral that an account must hold against its positions.
- **Notional.** A position's or an order's notional is its value at the current price.
- **Toxicity score.** A trade's markout is how far the reference price moves in the trade's favour
  in the five seconds after it. An account's toxicity score is built from its trades' markouts. A
  high score adds to the spread that the account pays.
- **Replay and the state tree.** To replay the log is to run its commands again through this
  repository's code, and to check the signed state roots. The state tree holds the state as leaves,
  one entry each, and the state root is the hash over all of them.
- **Standing.** A sub-account's standing is its owner's. Standing means the volume tier, the
  toxicity score and the MONKEY entitlement.
- **Promotion.** A promotion makes a member's standby key the vault's signing key, after the
  operator in office has failed.
- **Round trip.** A round trip is a trade reversed at the same reference price within five seconds.
- **Offset group.** An offset group is a set of markets whose opposite positions partly offset each
  other's margin. Offset groups apply only while the protocol parameters define them. A loading
  weights each market's exposure in its group. A group's floor share is the least share of the
  margin on its matched exposure that the group keeps.
- **Staking period.** Distributions are paid for each staking period, a day at launch, which the
  answers call an `epoch`.
- **Signer epoch.** The vault starts a new signer epoch each time that it installs a signing key.
- **Rotation set and daily turn.** The rotation set is the group of elected operators. Each day, a
  daily turn assigns one of them to run the trading server.
- **Log check.** While the rotation set has two or more members, another member checks the log
  before the enclave signs a withdrawal.
- **Tick and catch-up.** A tick is a command that moves the engine's time forward when nothing else
  happens. A catch-up is the scheduled work, such as rollovers, that a command first runs for the
  time since the command before it. The engine may defer part of a catch-up to later commands.
- **Position map and quote ladder.** A position map is `/v1/house/positions`, one market's client
  positions. A quote ladder is the list of executable prices by order size that the stream's quote
  subscription sends.

### Values in requests and answers

Request and answer bodies are JSON, and a request with a body must send
`Content-Type: application/json`.

| Kind of value | Form |
| --- | --- |
| Addresses | `0x` followed by 40 hexadecimal digits. Requests may use either case, and answers use lower case. |
| Prices, quantities and amounts | Decimal strings with at most nine decimal places, such as `"0.5"`. A request may also give a whole number as a JSON integer. No price, quantity or amount that a client supplies may exceed 1,000,000,000. |
| Currency | US dollars, unless the field says otherwise. Fields ending in `_usdc_units` count USDC base units, of which one USDC has 10^6. MONKEY amounts count base units of the 18-decimal token. Both are decimal strings. |
| Times | Milliseconds since the Unix epoch, as JSON integers. The `issued_at` and `expires_at` of a withdrawal authorisation are the exception, in seconds, as the vault reads them. |
| Rates | Integers in basis points, in fields ending in `_bps`. A basis point is one hundredth of one percent. Spread bands give their rate in tenths of a basis point, in `tenth_bps`. |
| Markets | Numbered by `id`, an unsigned 32-bit integer. |
| Hashes and signatures | `0x` followed by hexadecimal digits. |

### The log, seqs and offsets

The server handles every valid instruction it receives. It records the processed commands in a
public log in the order that they are processed. Each command carries a sequence number, `seq`,
which gives its place in the order of processing and starts at 0. Each command also carries a
timestamp, `ts`, the time at which the server processed it, which this page calls its sequenced
time.

Each command produces events, which describe its effects. An event is a JSON object whose `type`
names it in snake case, such as `fill` or `order_rejected`. A rejection's `reason` is an object
whose `kind` names it, such as `{"kind": "insufficient_margin", "equity": "…", "required": "…"}`.

At regular intervals the enclave signs a checkpoint. A checkpoint names a sequence number and the
state root after the command at that sequence number. The state root is a Merkle root over the
entire state, a fingerprint of it.

The log also holds each withdrawal authorisation that the enclave signs. A message's place in the
log is its offset, written `<seq>:<index>`. Index 0 is the command. Any checkpoint and withdrawal
authorisations that the server wrote at the same sequence number take the following indexes, in the
order in which it wrote them.

### Errors

A refusal has a JSON body of the form `{"error": "<message>"}`, with further fields where this page
says so. The status code tells the client what kind of refusal it is.

| Status | Meaning |
| --- | --- |
| 400 | The path, query or body holds a value the route does not accept. The server also answers 400 when the `X-Engine-Challenge` header is malformed, or when `X-Engine-Version` is neither `1` nor `2`. |
| 401 | The signature is missing, or it recovers to no key that may sign the request. |
| 403 | The account may not make this request yet, for example because it has never been credited. A payout reissue that screening refuses carries `{"error": "access refused", "reason": "<reason>"}`. A stream connection from a browser origin that is not allowed is also refused with 403. |
| 404 | No such resource. That covers an account that has never been credited, a proof that no checkpoint holds yet, and a route that this server does not offer. A path that matches no route gets 404 with an empty body. |
| 408 | The client did not send the body within `api.read_timeout`. |
| 409 | The nonce is not the signing key's next, with the next nonce in `expected`, or a copy of the same request is still being screened. A request that the engine rejected with no reason also gets 409, as [Logged refusals](#logged-refusals) describes. |
| 413 | The body is larger than `api.max_body_bytes`. |
| 415 | A request with a body did not send `Content-Type: application/json`. |
| 422 | The body is JSON but does not match the route's request, for example because of an unknown or missing field. |
| 429 | The client or the account is over a rate limit. `Retry-After` gives the wait in whole seconds. |
| 500 | The server failed to read its own records. The cause is in its log. |
| 501 | The server cannot offer the route in its current setup, for example a withdrawal request while custody has no finalized checkpoint service to pay it out. |
| 503 | The server cannot answer now. Where it expects to answer soon, it sends `Retry-After`. |

A request that the server rejects with a 4xx status uses no nonce. The log may still contain a short
record of the refusal, as [Logged refusals](#logged-refusals) describes. A request that reaches the
log in full is answered with status 200, even when the engine rejects it. In that
case the answer's events hold the rejection. A client therefore reads the events of every 200 answer
to learn the outcome.

The bodies of 400 refusals that come from parsing the path or query, and of 415 and 422 refusals,
are plain text rather than JSON.

### Durable answers

Every answer reflects only commands that the log has stored durably. A request to read state can
arrive while the newest batch of commands is still being written to storage. The answer then waits
for that batch, so no answer shows a state that a crash could undo.

### Paging

Routes that return a list take a `limit` and a cursor, and return `next`. Passing `next` back as the
cursor gives the following page, until `next` is `null`. Each route below states its own default and
maximum `limit`.

## Every route

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/health` | Answers `ok` while the server runs |
| GET | `/v1/status` | Whether the server accepts orders, and if not, why not |
| GET | `/v1/notice` | The operator's status notice |
| GET | `/v1/markets` | Every market but a binary option's strikes, with its specification, state and pricing |
| GET | `/v1/markets/{id}/marks` | One market's price history |
| GET | `/v1/benchmarks` | Benchmark interest rates and the next financing rollover |
| GET | `/v1/benchmarks/schedule` | The rollover schedule, for the operator's benchmark worker |
| GET | `/v1/accounts/{address}` | An account's balance, margin, positions and working orders |
| GET | `/v1/accounts/{address}/nonce` | A signing key's next nonce |
| GET | `/v1/accounts/{address}/stake` | An address's MONKEY stake, whether or not it ever deposited |
| GET | `/v1/accounts/{address}/eligibility` | The eligibility class an account has declared |
| GET | `/v1/accounts/{address}/history` | An account's events, newest first |
| GET | `/v1/accounts/{address}/financing/{seq}` | An account's financing charges at the rollovers of one command, with their proof |
| GET | `/v1/accounts/{address}/binary-payouts/{seq}` | An account's payouts at the binary strikes one command paid, with their proof |
| GET | `/v1/accounts/{address}/proof` | A proof of an account's balance and positions |
| GET | `/v1/accounts/{address}/preview` | What a market order of an exact size would do now |
| GET | `/v1/accounts/{address}/preview/multi` | What a multi-leg order of exact sizes would do now |
| POST | `/v1/orders` | Places an order |
| POST | `/v1/orders/oco` | Places two working orders of which a fill or cancel of either cancels the other |
| POST | `/v1/orders/multi` | Places market orders in two to ten markets that all fill or none does |
| POST | `/v1/orders/cancel` | Cancels one working order |
| POST | `/v1/orders/cancel-all` | Cancels every working order of an account |
| POST | `/v1/positions/close-all` | Closes whole positions in the markets named |
| POST | `/v1/positions/levels` | Sets a position's take profit and stop loss |
| POST | `/v1/eligibility` | Records an account's eligibility declaration |
| POST | `/v1/session-keys` | Registers a session key |
| DELETE | `/v1/session-keys` | Revokes a session key |
| POST | `/v1/sub-accounts` | Opens a sub-account |
| POST | `/v1/transfers` | Moves cash between an owner's accounts |
| GET | `/v1/access/pending/{chain_ref}` | A deposit waiting to be screened |
| GET | `/v1/access/holds/{chain_ref}` | A deposit held by screening |
| POST | `/v1/dev/deposit` | Credits an account without a chain deposit, on a server with simulated custody |
| POST | `/v1/withdrawals` | Requests a withdrawal |
| GET | `/v1/withdrawals` | The public withdrawal queue |
| GET | `/v1/accounts/{address}/withdrawals` | An account's requests in the withdrawal queue |
| GET | `/v1/accounts/{address}/payouts` | An account's unpaid withdrawals and their authorisations |
| POST | `/v1/accounts/{address}/withdrawals/{nonce}/reissue` | Asks for an expired withdrawal authorisation to be signed again |
| GET | `/v1/accounts/{address}/emissions` | A proof of an account's MONKEY entitlement |
| GET | `/v1/accounts/{address}/distributions` | A proof of an account's USDC distributions |
| GET | `/v1/accounts/{address}/exit` | Every proof an account needs for the vault's exit |
| GET | `/v1/monkey` | MONKEY emission, staking and distribution totals |
| GET | `/v1/monkey/activity` | The newest loss allocations, stakes, unstakes and slashes |
| GET | `/v1/monkey/distributions` | Closed distribution epochs |
| GET | `/v1/awards` | Bug bounty awards, the queue they are paid from and the cap on each payment |
| GET | `/v1/notes` | The senior notes' terms, totals, capacity and redemption queue |
| POST | `/v1/notes/subscribe` | Moves an account's cash into senior notes |
| POST | `/v1/notes/redeem` | Queues a redemption of an account's senior notes |
| GET | `/v1/binaries` | Each underlying's volatility level and the binary options listed on it, with prices and capacity |
| GET | `/v1/house` | The house's cash, net asset value, exposure and client positions |
| GET | `/v1/house/positions` | One market's client positions by close-out price and by profit |
| GET | `/v1/house/state` | The current trading settings, pending notices and the latest checkpoint |
| GET | `/v1/stats/series` | Time series behind the dashboards |
| GET | `/v1/operator` | The current operator key, elections and daily turns |
| GET | `/v1/operators` | The operator registry's candidates |
| POST | `/v1/standby/vouch` | Vouches for a rotation-set member's standby key |
| POST | `/v1/admin` | The operator's signed administrative commands |
| GET | `/v1/attestation` | The enclave's attestation |
| GET | `/v1/attestation/collateral` | The processor vendor's certificates and revocation list for the attestation |
| GET | `/v1/archive/{file}` | The log archive's manifest, or one completed log segment, or a redirect to the bucket's object that holds it |
| GET | `/v1/archive/snapshots/{file}` | The daily snapshots' manifest, or one daily snapshot, or a redirect to the bucket's object of it |
| GET | `/v1/stream` | The WebSocket stream of the log, quotes, status and notices |
| POST | `/v1/wrapped` | Another route's request, wrapped to the enclave's encryption key, as [Wrapped requests](#wrapped-requests) describes |

## Signing requests

Every request that acts for an account, apart from the simulated deposit, carries the account's
signature or the signature of a key that the account has authorised. The server checks signatures
under EIP-712, the Ethereum standard for signing typed, structured data, which wallets support
through `eth_signTypedData_v4`. Each signed request also carries a nonce and an expiry, so that one
signature authorises one request, once, for a few minutes.

### The domain

Every request is signed under one EIP-712 domain.

| Field | Value |
| --- | --- |
| `name` | `monkeytrading` |
| `version` | `1` |
| `chainId` | The id of the chain that holds the vault, which `custody.chain_id` sets |
| `verifyingContract` | The vault's address, which `custody.vault` sets |

Because the domain names the chain and the vault, a signature made for one deployment is worthless
on another. The local server that `config/dev.toml` configures uses chain 31337 and the zero address
as its vault.

### The `auth` object

Every signed request body, except a withdrawal reissue, carries an `auth` object:

```json
"auth": { "nonce": 7, "expires_at": 1792540800000, "signature": "0x…" }
```

| Field | Meaning |
| --- | --- |
| `nonce` | The signing key's next nonce. |
| `expires_at` | The latest time at which the server may process the request, in milliseconds since the Unix epoch. |
| `signature` | The 65-byte secp256k1 signature `r ‖ s ‖ v`, with `v` equal to 27 or 28, as wallets return it. |
| `pq` | Taken only by `POST /v1/admin`, as [Operator routes](#operator-routes) describes. No account key has an ML-DSA-65 half. A client request that carries `pq` is therefore refused with 401 `invalid signature`, and its nonce is not used. |

### Nonces

A nonce is a counter that each signing key's requests must use in order, so that each signed request
can take effect only once. `GET /v1/accounts/{address}/nonce` returns `{"next_nonce": <n>}`, the
nonce that the address's next signed request must carry. The answer is available for any address,
including one that has never been credited.

The account's key and each of its session keys count separately. A request that a session key signs
carries the session key's own next nonce, which the same route returns for the session key's
address.

A request whose nonce is not the signing key's next is refused with 409 and
`{"error": "invalid nonce", "expected": <n>}`. A request uses its nonce once it reaches the log,
even if the engine then rejects it. The same signed request can therefore never take effect twice.

### Expiry

The expiry bounds how long anyone who holds a signed request, including the host, can wait before
delivering it. It does not bound the order that the request places. A limit or stop order stays
working until it is executed or cancelled.

- When the expiry has already passed, the request reaches the log, and the engine rejects it with
  the reason `expired`. The rejection uses the nonce.
- The expiry may lie more than five minutes after the time at which the server processes the
  request. The request then reaches the log, and the engine rejects it with the reason
  `expiry_too_far`. The reason gives the latest expiry that the engine would have accepted, and the
  rejection uses the nonce.

### Typed data

Each route signs one EIP-712 type. The fields are signed in the order shown.

| Route | Type | Fields |
| --- | --- | --- |
| `POST /v1/orders`, naming no level | `OrderRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `uint64 clientId`, `uint32 market`, `string side`, `int128 qty`, `string kind`, `int128 price`, `bool hasMaxSlippage`, `int64 maxSlippageBps`, `bool reduceOnly` |
| `POST /v1/orders`, naming a take profit or stop loss | `OrderWithLevels` | The fields of `OrderRequest`, then `bool hasTakeProfit`, `int128 takeProfit`, `bool hasStopLoss`, `int128 stopLoss` |
| `POST /v1/orders`, naming a trailing stop | `OrderWithTrail` | The fields of `OrderWithLevels`, then `int64 trailBps` |
| `POST /v1/positions/levels`, naming no trailing stop | `SetPositionLevels` | `address account`, `uint64 nonce`, `int64 expiresAt`, `uint32 market`, `bool hasTakeProfit`, `int128 takeProfit`, `bool hasStopLoss`, `int128 stopLoss` |
| `POST /v1/positions/levels`, naming a trailing stop | `SetPositionTrail` | The fields of `SetPositionLevels`, then `int64 trailBps` |
| `POST /v1/orders`, marking a guaranteed stop | `OrderWithGuaranteedStop` | The fields of `OrderWithLevels`, then `bool guaranteedStop` |
| `POST /v1/positions/levels`, marking a guaranteed stop | `SetPositionLevelsGuaranteed` | The fields of `SetPositionLevels`, then `bool guaranteedStop` |
| `POST /v1/orders/oco` | `OcoRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `OcoLeg[2] legs`, where `OcoLeg` is `uint64 clientId`, `uint32 market`, `string side`, `int128 qty`, `string kind`, `int128 price`, `bool reduceOnly` |
| `POST /v1/orders/cancel` | `CancelRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `uint64 orderId` |
| `POST /v1/orders/cancel-all` | `CancelAllRequest` | `address account`, `uint64 nonce`, `int64 expiresAt` |
| `POST /v1/orders/multi` | `MultiOrderRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `MultiLeg[] legs`, `bool reduceOnly`, `bool hasMaxSlippage`, `int64 maxSlippageBps`, where `MultiLeg` is `uint32 market`, `string side`, `int128 qty`, `int128 quoted` |
| `POST /v1/positions/close-all` | `CloseAllRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `CloseEntry[] closes`, `bool hasMaxSlippage`, `int64 maxSlippageBps`, where `CloseEntry` is `uint32 market`, `int128 quoted` |
| `POST /v1/withdrawals` | `WithdrawalRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `int128 amount` |
| `POST /v1/notes/subscribe` | `SubscribeNotes` | `address account`, `uint64 nonce`, `int64 expiresAt`, `int128 amount` |
| `POST /v1/notes/redeem` | `RedeemNotes` | `address account`, `uint64 nonce`, `int64 expiresAt`, `int128 amount`, `bool whole` |
| `POST /v1/eligibility` | `EligibilityRequest` | `address account`, `uint64 nonce`, `int64 expiresAt`, `string statement` |
| `POST /v1/session-keys` | `RegisterSessionKey` | `address account`, `uint64 nonce`, `int64 expiresAt`, `address sessionKey`, `int64 sessionExpiresAt` |
| `DELETE /v1/session-keys` | `RevokeSessionKey` | `address account`, `uint64 nonce`, `int64 expiresAt`, `address sessionKey` |
| `POST /v1/sub-accounts` | `OpenSubAccount` | `address account`, `uint64 nonce`, `int64 expiresAt`, `uint8 index` |
| `POST /v1/transfers` | `TransferFunds` | `address account`, `uint64 nonce`, `int64 expiresAt`, `address to`, `int128 amount` |
| `POST /v1/admin` | `AdminRequest` | `uint64 nonce`, `int64 expiresAt`, `string command` |

The values in the signed message relate to the request body as follows:

- `nonce` and `expiresAt` are the `auth` object's `nonce` and `expires_at`.
- Prices, quantities and amounts are signed as integers in units of 10^-9, so a quantity of `"0.5"`
  is signed as `500000000`.
- `side` is `buy` or `sell`, and `kind` is `market`, `limit` or `stop`.
- An order's `price` is a market order's `quoted` price, or a limit or stop order's `price`.
- A value that the body leaves out is signed with its `has…` flag set to false and the value 0.
- A close-all request signs its `closes`, in the order in which the body lists them. A multi-leg
  order signs its `legs`, and a pair of linked orders signs its two `legs`, in the same way.
- A multi-leg order's leg `side` is `buy` or `sell`, and its `reduceOnly` is the body's
  `reduce_only`.
- A declaration's `statement` is the exact sentence of the declared class, given under
  [Eligibility declarations](#eligibility-declarations).
- A session-key registration's `sessionExpiresAt` is the body's `expires_at`, the time at which the
  key itself expires.
- An admin request's `command` is the administrative command's JSON as the engine encodes it.

[`crates/core/tests/fixtures/eip712.json`](../crates/core/tests/fixtures/eip712.json) holds the
typed data and signature of each client request type for a published test key, and
[`crates/core/examples/sign_request.rs`](../crates/core/examples/sign_request.rs) signs a request
body as a client does. The example's documentation lists the kinds of request that it signs.

The example reads the account's private key from the environment variable `SIGNER_KEY`. From the
repository root, with Cargo and `jq` 1.6 or later, this command puts the fixture's key there and
signs the fixture's first request:

```shell
SIGNER_KEY=$(jq -r .private_key crates/core/tests/fixtures/eip712.json) \
  cargo run -p engine-core --example sign_request -- \
  31337 0x5FbDB2315678afecb367f032d93F642f64180aa3 0 1792540800000 order \
  "$(jq -c '.requests[0].body' crates/core/tests/fixtures/eip712.json)"
```

The arguments before the body are the fixture's values, in this order:

1. the chain ID;
2. the vault's address;
3. the nonce;
4. the expiry, in milliseconds since the Unix epoch;
5. the kind of request.

To sign a request for a running trading server, pass that server's chain ID and vault address. Pass
an expiry no more than five minutes after the time at which the server will process the request. The
key in `SIGNER_KEY` and the nonce depend on who signs:

- For an account's own request, `SIGNER_KEY` holds the account's private key, and the nonce is the
  account's next nonce.
- For a sub-account's request, `SIGNER_KEY` holds the owner's private key, because the owner signs
  for the sub-account. The nonce is the sub-account's own next nonce.
- For a request that a session key signs, `SIGNER_KEY` holds the session key's private key, and the
  nonce is the session key's own next nonce.

[Nonces](#nonces) says how to read each next nonce.

The command prints the request body with its `auth` object added. The signature in the output
equals the fixture's `signature` for that request.

### Admission

Before a signed request reaches the log, the server checks it in the following ways:

- The signature must recover to the account's address, or to its owner's address for a sub-account.
  For a request that a session key may sign, it may instead recover to a session key that the
  account registered.
- The account must have been credited at least once. An eligibility declaration and a session-key
  request are the exceptions, as [Funding an account](#funding-an-account) describes.
- The nonce must be the next of the account the request names, or of the session key that signed it.
- The account must be within its request rate, as [Limits and refusals](#limits-and-refusals)
  describes.
- The server then screens certain requests, as [Screening](#screening) lists.
- A sub-account's request is screened as its owner's, and takes its owner's share of the screening
  capacity.

These requests never reach the log, and use no nonce:

- a body that the route cannot accept, rejected before its signature is recovered;
- a request whose signature recovers to no key that may sign it;
- a request on a nonce that the signing key has already used, which the log's own nonces prove;
- a request over the rate limit on its client's address, `api.per_ip`;
- a never-credited wallet's request over its client's share of the budgets that
  [Accounts that have never been credited](#accounts-that-have-never-been-credited) describes;
- a declaration from a never-credited wallet whose deposit is pending, over its client's rate for
  such declarations;
- a copy of a request that is still being screened;
- a request past the refusal allowance that [Logged refusals](#logged-refusals) describes.

The log contains a record of every other refusal with its reason, so anyone who replays the log can
check the refusal. A replay cannot check a failed screening that the server reports, such as the
lack of a screening slot.

A request with a nonce ahead of the next, or one that fails the credit or rate check, is logged as a
short record. Such a refusal uses no nonce, so the request remains valid until its expiry. Any other
request reaches the log in full. When the engine processes a request, it checks the signature, the
nonce and the expiry again. A request that the engine then rejects uses its nonce, and the answer's
events hold the rejection.

When two copies of one signed request arrive together, both can pass these checks. The engine then
processes one copy and rejects the other with the reason `invalid_nonce`. A copy that arrives while
the first is still being screened is refused with 409 `the same request is already being screened`.

### Session keys

A session key is a short-lived key, typically held in a browser, that an account authorises to trade
on its behalf without a wallet prompt for every order. A session key may sign orders, pairs of
linked orders, cancels, cancel-all and close-all requests, and take profit and stop loss requests. A
session key can never move funds. A withdrawal that a session key signs reaches the log and is
rejected with the reason `session_key_scope`.

An account registers a key with `POST /v1/session-keys` and revokes one with
`DELETE /v1/session-keys`. Only the account's own key may sign either request. A session key's
signature on either is refused with 401 `invalid signature`.

| Field | Registration | Revocation | Meaning |
| --- | --- | --- | --- |
| `account` | Required | Required | The account's address. |
| `session_key` | Required | Required | The session key's address. |
| `expires_at` | Required | Not taken | When the key stops working, in milliseconds. It must be in the future and at most 24 hours after the time at which the server processes the registration. |
| `auth` | Required | Required | The account's signature, nonce and request expiry. |

The answer is the events of the command: `session_key_registered`, `session_key_revoked`, or
`session_key_rejected` with its reason. An account may hold at most 10 live keys. An account may
introduce at most 100 new key addresses at once, and the allowance grows back by one address an
hour. Registering an address that the account has used before introduces nothing. A registration
past either limit is rejected with the reason `too_many_session_keys`.

A revoked key's requests reach the log and are rejected with the reason `session_key_revoked`. An
expired key's requests are rejected with the reason `session_key_expired`. Each rejection uses the
key's nonce. All of an account's session keys share one request rate, apart from the account's own,
so a key that floods the server cannot stop the account from revoking it.

## Signed answers

The enclave signs every answer under `/v1`, including refusals. A client can therefore check that
the answer came from the attested enclave, and that it answers the request the client sent. Each
answer carries two signatures over the same digest, an ECDSA signature and an ML-DSA-65 signature,
and a client accepts the answer only when both verify.

Five routes are not signed: `/v1/health`, `/v1/attestation`, `/v1/attestation/collateral`,
`/v1/archive/{file}` and `/v1/archive/snapshots/{file}`. The attestation and the archive carry their
own proofs, and the health check carries nothing to rely on.

### The challenge

A client binds an answer to its own request with a challenge. The challenge is 32 random bytes, sent
as 64 hexadecimal characters without `0x` in the `X-Engine-Challenge` header. A request without the
header is answered under 32 zero bytes, which proves where the answer came from but not that it is
fresh. A request whose challenge is not 64 hexadecimal characters is refused with an unsigned 400.

A client sends a new random challenge with every request whose answer it relies on. It verifies the
answer against the challenge, method, path and body that it sent itself, never against the challenge
that the answer echoes.

### Headers

| Header | Content |
| --- | --- |
| `X-Engine-Signature` | The enclave's secp256k1 ECDSA signature over the digest below. It is 65 bytes, `r`, `s` and `v` with `v` 27 or 28, as `0x` hexadecimal. |
| `X-Engine-Signature-PQ` | The enclave's ML-DSA-65 signature (FIPS 204, with an empty context) over the ASCII text `engine.hybrid.v1` followed by the digest below. It is 3,309 bytes as standard base64 with padding, 4,412 characters. |
| `X-Engine-Time` | The server's time when it answered, in milliseconds since the Unix epoch. |
| `X-Engine-Seq` | The sequence number of the last command that the log had stored when the server answered, or 0 before the first. |
| `X-Engine-Challenge` | The challenge the answer is signed under, as lower-case hexadecimal. |
| `Cache-Control` | Always `no-store`, so that no cache keeps an answer bound to one request's challenge. The signature does not cover this header. |

The signature covers the keccak-256 hash of the following values, concatenated in this order at the
widths given:

1. The ASCII text `engine.response.v1`.
2. The chain id, as an unsigned 64-bit big-endian integer.
3. The vault's address, 20 bytes.
4. The challenge, 32 bytes.
5. The time, as an unsigned 64-bit big-endian integer.
6. The sequence number, as an unsigned 64-bit big-endian integer.
7. The HTTP status, as an unsigned 16-bit big-endian integer.
8. The SHA-256 hash of the method, a zero byte, and the path and query exactly as sent.
9. The SHA-256 hash of the request body, which is empty when the request had none.
10. The SHA-256 hash of the answer's body as sent, which is empty for a `HEAD` request.

The ECDSA signature must recover the attestation's `enclave_address`, and the ML-DSA-65 signature
must verify under the attestation's `pq_public_key`. A client checks ECDSA first, then ML-DSA.

A client requires the ML-DSA signature because the attestation it verified names the key, never
because the answer carries one. An answer whose `X-Engine-Signature-PQ` is missing or altered is
therefore refused. Both headers are on the CORS expose list, so a page can read them.
[`crates/wire`](../crates/wire/README.md) holds these definitions and the checks a client runs, and
[`crates/verify-wasm`](../crates/verify-wasm/README.md) builds the same checks for browsers.

### Verifying an answer

`engine verify-response` checks a saved answer. The following commands send a request with a new
challenge to the local server and verify the answer:

```shell
API=https://127.0.0.1:8080
CHALLENGE=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
curl -sk -o attestation.json $API/v1/attestation
curl -sk -D headers -o body -H "X-Engine-Challenge: $CHALLENGE" $API/v1/markets
cargo run -p engine-node -- verify-response \
  --signer "$(jq -r .enclave_address attestation.json)" --attestation attestation.json \
  --chain-id 31337 --vault 0x0000000000000000000000000000000000000000 \
  --challenge $CHALLENGE --path /v1/markets --headers headers --body body
```

The last command prints
`verified: status 200, signed by 0x… and ML-DSA key 0x… at <time> ms, log head seq <seq>`. If a
single byte of the saved body has changed, it prints
`Error: the signature is not the attested key's over these bytes` instead. If the ML-DSA signature
is missing, it prints `Error: no ML-DSA signature, which the attested identity requires`.

For a `POST`, add `--method POST` and `--request-body <file>`, where the file holds the exact body
that was sent.

The ML-DSA-65 key comes from exactly one of two options:

| Option | Key |
| --- | --- |
| `--attestation <file>` | The `pq_public_key` of the saved attestation, whose bundle must name `--signer` and bind that key. |
| `--pq-key <file>` | A file holding the key as standard base64, as the attestation's `pq_public_key` serves it. |

Against a live server, take the address and the key from an attestation that you have verified with
`engine verify-attestation`. Take the chain id and the vault from the deployment you trade on.
`engine verify-frames` takes the key in the same two ways, as [Signed frames](#signed-frames)
describes.

### Version 2 answers

A client that sends `X-Engine-Version: 2` gets a version 2 answer. It carries the headers above and
also names the history it comes from: the vault's signer epoch, the operator turn the enclave holds,
and a log head. A request without the header, or with `1`, gets a version 1 answer.

| Header | Content |
| --- | --- |
| `X-Engine-Version` | `2`. |
| `X-Engine-Epoch` | The vault's signer epoch that the enclave signs under. |
| `X-Engine-Turn` | The daily operator turn that the enclave holds, or 0 while no turn runs. |
| `X-Engine-Position` | The enclave's position in that turn, or 0 while no turn runs. |
| `X-Engine-History-Seq` | The sequence number of the log head that the answer names. |
| `X-Engine-Prefix` | The cumulative command prefix after the command at that sequence number, as `0x` and 64 hexadecimal characters. A checkpoint's `prefix` and a log head's link hold the same value. |

Both signatures cover the keccak-256 hash of the following values, concatenated in this order at the
widths given:

1. The ASCII text `engine.response.v2`.
2. The chain id, as an unsigned 64-bit big-endian integer.
3. The vault's address, 20 bytes.
4. The signer epoch, as an unsigned 64-bit big-endian integer.
5. The turn, as an unsigned 64-bit big-endian integer.
6. The position, as an unsigned 16-bit big-endian integer.
7. The log head's sequence number, as an unsigned 64-bit big-endian integer.
8. The cumulative command prefix, 32 bytes.
9. The keccak-256 hash of values 4 to 10 of the version 1 digest, concatenated in that order.

The fields that a fault proof reads come first. A contract can therefore compute the digest from
them and the final hash alone.

The log head is one at which the enclave could also sign a log head of its own. During an operator
turn with other members, it is the newest sequence number that a member has confirmed. The server
stops taking commands one heartbeat interval of the operator schedule after it timestamped the first
command past that head. That interval is 140 seconds at launch. After a pause in sequencing, the
head can be older.

Otherwise the head is the newest command with an ML-DSA-65 seal right after it. The server places
such a seal at least every 5 seconds, so the head trails `X-Engine-Seq` by at most about that. While
there is no such head, a version 2 answer goes out unsigned.

A client that asked for version 2 refuses an answer without these headers, so a server cannot answer
it in version 1. The headers are on the CORS expose list, and a page may send `X-Engine-Version`.
`engine verify-response --answer-version 2` checks a saved version 2 answer. It prints the line
above, followed by the history and the inner hash:

```text
, naming signer epoch <e>, turn <t> position <p>, prefix 0x… at seq <s>, inner 0x…
```

The inner value is the hash of values 4 to 10, which a fault proof takes beside the history.

**What a version 2 answer proves.** The enclave's key signed the history that the answer names. A
checkpoint, a log head, or another version 2 answer or frame of the same signer epoch may name
another prefix at the same sequence number. The two then prove that the key signed two histories.

Anyone can submit such a pair to the vault's fault proof contract, which strikes the epoch, as
[Fault proofs](security-model.md#fault-proofs) describes. A version 2 answer proves nothing when its
body is false but it names the true history. It proves a conflict only against a signed artefact at
the same sequence number. A version 1 answer names no history and proves no conflict.

### When an answer is unsigned

The server signs its time only while that time is trustworthy. It takes its clock from signed
readings from independent Roughtime servers and checks it against them. The server signs nothing
while the latest reading is more than 60 seconds old. It also signs nothing while its clock is more
than `time.max_drift` from that reading. Its answers then go out without `X-Engine-Signature` or
`X-Engine-Signature-PQ`, and its signed stream connections close.

The exception is a connection with `heads=1` on a server that holds a daily operator turn. It stays
open, as the stream section describes.

Some answers are produced before the signing step and are never signed:

- a 429 from the per-client rate limit;
- a 408 or 413 from reading the body;
- the answer to a browser's preflight request;
- a 403 refusal of a stream connection from a browser origin that is not allowed.

A client treats an unsigned answer on a signed route as no answer. It may retry the request.

### Confirming a refusal

A signature proves that the enclave sent an answer, not that the answer belongs to the only delivery
of the request. Someone who relays the traffic can deliver a copy of a signed request first, and the
server then refuses the client's own copy, for example with 409 for its nonce. Both answers verify.

**Before treating an order, a cancel or a withdrawal as refused, read the account again with
`GET /v1/accounts/{address}` or `GET /v1/accounts/{address}/withdrawals` under a new challenge, and
check whether the change took place.** A next nonce higher than the request's does not show that the
request took effect, because a request that the engine rejects also uses its nonce.

## Wrapped requests

TLS keeps a request private only from a party that holds no certificate the client trusts. A proxy
that inspects TLS with its own root can read every request and answer, and so can a wrongly issued
public certificate or a compromised device. Such a party cannot forge a request or an answer,
because both are signed. It can read orders, positions and account data, however.

A client therefore wraps each request to an encryption key that the enclave holds and that its
attestation identifies. The party in between can then read neither the request nor its answer.

### The encryption key

The enclave holds an X-Wing key pair. X-Wing combines X25519 with the post-quantum ML-KEM-768, so a
wrapped message stays private unless both are broken. The enclave generates the key, seals it with
its other keys, and hands it to the next release with them. The key therefore stays the same across
restarts, upgrades and daily turns.

The key changes when a member takes over from a failed operator, and when a trading server starts
with new keys. A request wrapped to the old key then does not open. When a wrapped request receives
a 400 in the clear, the client reads `GET /v1/attestation` again, verifies it, and wraps to the key
that it identifies.

`GET /v1/attestation` serves the public key as `encryption_key`, and the attestation's bundle binds
its key id. A client accepts the key only from an attestation that it has verified, and never wraps
to a key that it received any other way.

### Sending a wrapped request

A client sends every request as `POST /v1/wrapped`, with `Content-Type: application/octet-stream`.
The body holds the request as the client would send it unwrapped. That is its method, its path and
query, its `X-Engine-Challenge` and `X-Engine-Version` values, and its body.

The server opens the request inside the enclave. It handles the request exactly as it handles the
same request sent unwrapped, and signs the answer in the same way. It then wraps the whole answer,
with its status, its headers and its body.

The outer answer to a request that opens has status 200, whatever the wrapped answer's status is.
The one exception is a 500, described below. The client opens the answer and verifies it as [Signed
answers](#signed-answers) describes. It verifies against the method, path, challenge and body that
it wrapped. [`crates/wire`](../crates/wire/README.md) holds the format. The browser verifier's
`wrapRequest` and `unwrapAnswer` build and open it.

A request that does not open under the enclave's key is rejected with a 400 that is neither wrapped
nor signed. A wrapped request may not specify a path outside `/v1/`, nor `/v1/wrapped`,
`/v1/stream` or a route under `/v1/archive/`. Such a request receives a wrapped 400 that is not
signed.

A request from a browser carries an `Origin` header, and its wrapped request may not specify
`/v1/admin`. Such a request receives a wrapped 403 that is not signed. When the server fails to wrap
an answer, it answers 500 in the clear, and raises the Critical alert `wrapped_answer_failed`.

The body of a wrapped request may hold up to four thirds of `api.max_body_bytes` plus 16 KiB, which
leaves room for the wrapping. The body that the wrapped request carries is still limited to
`api.max_body_bytes`. A longer one receives a wrapped 413 that is not signed.

### The format

Wrapping uses HPKE, defined in RFC 9180, in its base mode. The suite is X-Wing (KEM `0x647a`),
HKDF-SHA256 and ChaCha20-Poly1305. A wrapped request holds the following, in order:

1. The six bytes `64 7a 00 01 00 03`, which are the suite's KEM, KDF and AEAD identifiers.
2. The 1,120-byte X-Wing encapsulation to the encryption key.
3. The sealed plaintext. Its HPKE `info` is the ASCII text `engine.wrap.request.v1` followed by the
   six suite bytes.

The plaintext starts with a fresh 1,216-byte X-Wing public key, the answer key. The framed request
follows it. A framed message is its length as an unsigned 32-bit big-endian integer, then the
message, then zero bytes up to the next multiple of 256 bytes. Every message is sealed with empty
associated data, at the next sequence number of its direction's HPKE context.

The request is JSON with the fields `method` and `path`. The method is `GET`, `HEAD`, `POST` or
`DELETE`. The optional fields `challenge` and `version` carry the two header values, and the
optional `body` carries the body in standard base64. The answer to a wrapped `HEAD` request carries
no body, in the same way as the answer to an unwrapped one.

The wrapped answer is a 1,120-byte encapsulation to the answer key, followed by the sealed framed
answer. Its HPKE `info` is the ASCII text `engine.wrap.answer.v1`, the six suite bytes, and the
request's encapsulation. An answer therefore opens only as the answer to its own request.

The answer is JSON with the fields `status`, `headers` and `body`. `headers` is a list of name and
value pairs, each name in lower case, including the signature headers. `body` is the body in
standard base64.

### Requiring wrapped requests

With `api.require_wrapped` set, the server rejects an unwrapped request with 403. The message points
to `/v1/wrapped`. The setting is off by default, so a client that does not wrap is still served.

The following routes accept unwrapped requests whatever the setting:

- `/v1/attestation` and `/v1/attestation/collateral`, from which a client learns the key;
- `/v1/health`;
- `/v1/stream`, whose quote requests must then be wrapped, as
  [Wrapped quotes](#wrapped-quotes) describes;
- `/v1/admin`, which the operator's tools send;
- `/v1/standby/vouch`, which other members' trading servers send. Its request and answer hold only
  what the member then publishes on chain, so wrapping would hide nothing;
- every route under `/v1/archive/`, which serves public files.

### What wrapping does not hide

A party that reads the traffic still sees when a client sends each request. It also sees the
client's IP address, and the size of each request and answer, rounded up to a multiple of 256
bytes.

A party in between can refuse a wrapped request, for example with a 400 in the clear. **A client
that wraps never sends the same request unwrapped after a refusal, whatever the server's setting.**
An unwrapped copy would show the party what the wrapped request hid.

A party that records a wrapped request can send it again, and the enclave runs it again. The nonce
of a signed request stops a second order, cancel or withdrawal from taking effect. The answer to the
copy is wrapped to the client's answer key, so the party cannot read it.

Requests are wrapped to the enclave's encryption key, which lasts until the key changes. A party
that records requests and later learns that key can read them. It cannot read the answers or the
stream frames, because each is wrapped to a fresh answer key that the client keeps only for the
exchange.

The public log records every order with its account and the time at which the server processed it.
A party that compares those times with the times at which a device sent requests can therefore link
the device to an account.

## Limits and refusals

### Rate limits

The server counts requests in token buckets. Each bucket holds a number of requests, called its
burst, and refills at a steady rate. A request over a limit on its client is rejected with 429 and a
`Retry-After` header that gives the wait in whole seconds. A signed request over a limit on its
account is logged as a short record. Its answer depends on the reason that the engine logs, as
[Logged refusals](#logged-refusals) describes.

| Limit | What it counts | Setting |
| --- | --- | --- |
| Per client | Every request from one client address. | `api.per_ip` |
| Per account | Every signed request for a credited account whose volume tier sets no rate. Every request of the operator, and every payout reissue. | `api.per_account` |
| Per volume tier | Every signed request for a credited account, at its volume tier's rate. | The tier table in the trading settings, and `api.request_bursts` |
| Per account's session keys | Every request that the account's session keys sign, together, at the same rate as the account. | As the account's |
| New connections per client | Connections opened by one client, closed before the TLS handshake when over. | `api.per_ip_connections` |

A client is its connection's source address. An IPv6 client counts by its /64 block. The server
ignores forwarding headers such as `X-Forwarded-For`, which anyone can forge. Behind a pass-through
proxy that the operator lists under `[api.proxy_protocol]`, the client is the address that the
proxy's PROXY protocol v2 header names.

A credited account's request rate depends on its volume tier, which depends on the volume it has
traded over the last 30 days. Each of the account's buckets holds as many requests as its rate
allows in the number of seconds that `api.request_bursts` sets. The production template sets 2
seconds, and a production build refuses more than 5. The production trading settings set these
rates:

| Volume tier | Signed requests a second |
| --- | --- |
| 0 | 2 |
| 1 | 5 |
| 2 | 10 |
| 3 | 20 |

A request over its tier's rate gets a 429 whose body names the tier and its rate, such as
`{"error": "rate limited", "tier": 0, "requests_per_second": 2}`. `GET /v1/accounts/{address}` shows
an account's tier and rate under `volume`.

The engine also stores a credited account's buckets in its state. Each bucket refills at the
account's tier's rate, or at 10 requests a second when the tier sets no rate. Each contains 2
seconds of that rate. A request that reaches the log in full spends a token from them, and the
engine never rejects it for an empty bucket. The engine rejects a short record with the reason
`rate_limited` while the request's bucket contains no token.

### Accounts that have never been credited

A wallet that has never been credited can have two kinds of request logged in full. It can send an
eligibility declaration and, once it has declared, session-key registrations and revocations. Those
requests cost the wallet nothing, so the server limits them with budgets apart from the rates above,
set in `[api.fresh_accounts]`. The wallet's other signed requests are logged as short records, as
[Logged refusals](#logged-refusals) describes.

Each such request takes a token from its client's share and from a budget that all clients share.
A request over its client's share is rejected with 429
`too many new wallets are being set up; try again later` and `Retry-After`, and nothing is logged.

A request over the shared budget is logged as a short record. The engine stores a shared budget of
its own, of 60 requests a minute with a burst of 120. While that budget is empty, the engine rejects
the record with the reason `setup_budget`, and the request gets the same 429. Otherwise the record
has no reason, and the request gets 409.

A production build allows at most 60 such requests a minute across all clients, with a burst of 120.
From one client, it allows at most 12 a minute, with a burst of 6. A declaration from an account
whose deposit is already waiting for it takes no token from these budgets, but is held to a rate of
its own. [`config/access-source.md`](../config/access-source.md) describes the budgets in full.

### Logged refusals

The log records each refusal of a signed request that changes no state as a short record. Short
records cover these requests:

- a request with a nonce ahead of the signing key's next;
- a request over a limit on its account;
- a request from an account that has never been credited, other than a declaration or a session-key
  request;
- a session-key request from such an account before it declares.

A request on a nonce that the signing key has already used is rejected with 409, and nothing is
logged. The log's own nonces prove that refusal.

The record contains the account, the signing key's address, the nonce, the expiry, the kind of
request and the digest that the signature covers. It contains no signature and no body, so nobody
can send the request again from the public log.

The engine finds the reason for the record from its own state when it processes the record. It
logs the record with that reason in a `request_refused` event, such as:

```json
{"type": "request_refused", "account": "0x…", "signer": "0x…", "nonce": 7, "reason": {"kind": "invalid_nonce", "expected": 8}}
```

The server answers the request with the status that the reason gives. It answers 409 for
`invalid_nonce`, 403 for `not_credited` and `not_declared`, and 429 for `rate_limited` and
`setup_budget`.

The engine may find no reason, for example when the account's bucket has refilled since the server
checked it. The event's `reason` is then `null`. The server answers 409
`the request was refused with no reason; it may be sent again`, and the client may send the same
request again.

Records take tokens from a refusal allowance:

| Allowance | Rate | Burst |
| --- | --- | --- |
| Each credited account's records | 1 a second | 20 |
| The records of all accounts that have never been credited | 1 a second | 60 |
| Every account's records | 10 a second | 600 |

A request whose record would go past its allowance is rejected with 429 and `Retry-After`, and
nothing is logged.

### Screening

The server screens these requests before they reach the log:

- orders, multi-leg orders and pairs of linked orders;
- close-all requests, and take profit and stop loss requests;
- withdrawals and payout reissues;
- eligibility declarations;
- sub-account openings and transfers;
- senior note subscriptions and redemptions.

Cancels, cancel-all requests and session-key requests are not screened.

Screening uses the decision of the access source, the screening provider that the configuration
names, which [`config/access-source.md`](../config/access-source.md) describes. The decision is
about the account and the client's address.

The server keeps one decision for each account and address, and uses it for each of their requests
while it is fresh. While the account sends requests from that address, the server asks the source
again before the decision runs out. A request with a fresh decision therefore does not wait for the
source.

A request with no decision waits for the source's answer. A refusal is kept and used in the same way
until it runs out. The engine records the decision with the request, and rejects the request in the
log if the decision does not allow it.

A request that waits for the source holds one of a limited number of screening slots while the
source answers. One account's requests, including its session keys', and one client's requests may
hold only a share of the slots. Declarations may hold at most half of the slots.

Some slots are kept for requests that the account's state shows can reduce risk when the request
arrives. These are:

- a reduce-only order, or a take profit and stop loss request, in a market where the account holds a
  position;
- a close-all request naming at least one such market;
- a withdrawal while the account has cash it can withdraw;
- a payout reissue;
- a pair of linked orders whose two legs are reduce-only in markets where the account holds a
  position;
- a multi-leg order that is reduce-only, when the account holds a position in every market it names.

An account holds at most one of the kept slots at a time. Any other request takes one of the other
slots, including a reduce-only order in a market where the account holds no position.

A request past its share, or one that finds every slot it may take in use, reaches the log with a
failed screening. The engine rejects it with the access reason `screening_capacity`, and the
rejection uses the nonce. A copy of a request that is still being screened is rejected with 409, and
nothing is logged.

### Size, time and connection limits

| Limit | Refusal | Setting |
| --- | --- | --- |
| Request body size | 413 | `api.max_body_bytes` |
| Time to send the headers, and again the body | 408 for the body; the connection is closed for the headers | `api.read_timeout` |
| Time to finish the TLS handshake | The connection is closed | `api.handshake_timeout` |
| Open connections, in total and from one client | The connection is closed before its TLS handshake | `api.max_connections`, `api.max_connections_per_ip` |
| Open stream connections | 503 `too many stream subscribers` | `api.max_subscribers` |
| Time for a client to take an answer or a stream message | The connection is closed | `api.send_timeout` |

### A server frozen for a move

Before a deployment moves to a new vault, its operator starts the server with `engine run --frozen`.
The new vault's servers run frozen until the public opening.

A frozen server answers every client `POST` and `DELETE` with 503
`the node is frozen for a move to a new vault and takes no client request`, and the request never
reaches the log. The refused requests include these:

- orders, cancellations and requests to close positions;
- take profit and stop loss requests;
- session-key registrations and revocations, and eligibility declarations;
- withdrawals and payout reissues;
- simulated deposits.

Reads, the stream, `POST /v1/admin` and `POST /v1/standby/vouch` answer as before.

A server whose signing key the vault retired after a proven fault refuses the same requests. It answers each one with
503 and the message
`the vault struck this node's checkpoints and retired its signer: it takes no client request, and trading resumes under the next signer`.
It keeps answering reads and the stream. Trading resumes on the server that holds the next signing key.

### Browser origins

A web page may call the API only from an origin that `api.allowed_origins` lists, such as
`https://console.example.com`. The list is empty by default, and a production build accepts only
`https` origins. Because the attestation binds the configuration, changing the list requires a new
release.

An answer to a request from a listed origin carries `Access-Control-Allow-Origin` with that origin
and `Vary: Origin`, including on refusals.

A listed origin may read `Retry-After` and these `X-Engine-*` headers: `X-Engine-Signature`,
`X-Engine-Signature-PQ`, `X-Engine-Time`, `X-Engine-Seq` and `X-Engine-Challenge`. It may also read
the version 2 headers `X-Engine-Version`, `X-Engine-Epoch`, `X-Engine-Turn`, `X-Engine-Position`,
`X-Engine-History-Seq` and `X-Engine-Prefix`.

A preflight `OPTIONS` request to any `/v1` route from a listed origin is answered with 204. The
answer allows the methods `GET`, `POST`, `DELETE` and `OPTIONS` and the headers `Content-Type`,
`X-Engine-Challenge` and `X-Engine-Version`, with a cache time of 600 seconds. A preflight counts
against the client's rate like any other request.

Browsers do not apply these rules to WebSockets, so the stream checks the origin itself. A stream
connection whose `Origin` header names an origin that is not listed is refused with 403
`origin not allowed`. A connection without an `Origin` header, as from a program rather than a
browser, is not affected. `/v1/admin` never sends these headers, so no web page can call it.

## Markets and prices

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/markets` | Every market, with its specification, state and pricing |
| GET | `/v1/markets/{id}/marks` | One market's price history |
| GET | `/v1/status` | Whether the server accepts orders, and if not, why not |
| GET | `/v1/notice` | The operator's status notice |
| GET | `/v1/benchmarks` | Benchmark interest rates and the next financing rollover |
| GET | `/v1/benchmarks/schedule` | The rollover schedule, for the operator's benchmark worker |

### Markets

`GET /v1/markets` returns an array with one object per market. Each object holds the market's
specification and its state.

| Field | Meaning |
| --- | --- |
| `id`, `symbol`, `asset_class` | The market's number, its name such as `BTC-USD`, and its asset class. |
| `quote_currency` | The currency its prices are quoted in, present only when it is not US dollars. |
| `schedule` | The market's trading hours. |
| `margin_tiers` | The margin bands. Each band's rate in basis points, `bps`, applies to the part of a position's value up to `up_to` US dollars. The last band's `up_to` is `null`. |
| `spread_tiers` | The spread bands. Each band's rate in tenths of a basis point, `tenth_bps`, applies to the part of a position's value up to `up_to` US dollars. |
| `price_rules` | How the market is priced. At least `min_sources` venues must have quoted within `max_age_ms`, and their quotes must agree to within `max_divergence_bps`. |
| `max_slippage_bps` | The furthest a market order's execution price may be from the price the client was quoted. |
| `financing` | The benchmark rate the market's financing follows, its markup in basis points a year, and its day basis. |
| `house_cap_bps`, `house_cap_floor` | The cap on the house's net exposure in the market, as a share of its net asset value with a floor in US dollars. |
| `min_order_notional` | The smallest value, in US dollars, of an order that opens or increases a position. |
| `contracts` | For a market priced from futures, the contracts it rolls through. |
| `sources` | The sources the market takes quotes from. Each has the `name` its quotes carry and its own symbol for the market, `product`. For a market priced from futures, `contracts` gives that source's symbol for each contract it quotes. The engine rejects a quote from any other source. The field is absent when the listing names no sources. Such a market takes a quote from any source, except an option series, which takes no quotes. |
| `markout_floor_bps` | The least value, in basis points as a decimal string, of the market's markout spread. The markout spread is the typical short-term price move. The toxicity score measures each trade's markout in units of it. |
| `weekend_margin_bps`, `weekend_margin` | The margin rate over the market's weekend gap, and when it next applies, as described below. Both are absent for a market without a weekend margin. The production trading settings give no market a weekend margin. |
| `min_level_distance_bps` | How far beyond the closing price a take profit or stop loss must lie. |
| `guaranteed_stop` | Present only for a market that offers guaranteed stops. The list after this table gives its fields. |
| `knock_out` | Present only for a knock-out market. It gives the `direction`, `bull` or `bear`, and the `underlying` market whose price it follows, as [Knock-outs](#knock-outs) describes. |
| `option` | For an option series, the market it is on, `underlying`, its `kind` (`call` or `put`), its `strike` and its `expiry`. A series is never `open`. Its `mark` is the option's price from the underlying's price, the volatility surface set for its expiry, and the time, not a venue quote. Its `pricing` shows no venues. Absent for any other market. |
| `open` | Whether the market trades now. The market trades when its exchange is open and it is in no pre-open window. After a window, it also needs its reopening price. |
| `pre_open` | Present only while the market is in a pre-open window, or waits after one for its reopening price. `from` is when the market entered the window. `until` is when the window ends, in milliseconds since the epoch, as described below. Windows that overlap keep the first one's `from`. |
| `reduce_only` | Whether the market accepts only trades that reduce a position, by its own setting or because every market is reduce-only. |
| `mark` | The market's last reference price, or `null` before its first. |
| `fx_mark` | For a market quoted in another currency, the exchange rate its US dollar values use, and `null` otherwise. |
| `stress_level` | The market's stress level, which widens its spreads in turbulent conditions. |
| `pricing` | Whether the market has a price now, and what each of its venues is doing. |

A market's `guaranteed_stop` holds these fields:

- `premium_tenth_bps`, the premium in tenths of a basis point of the position's value at the stop's
  level;
- `min_distance_bps`, how far beyond the closing price a guaranteed stop must lie at stress level 0;
- `gap_budget_bps`, the gap that the house assumes when it sizes its worst-case loss;
- `cap_bps`, the share of the market's house cap that this loss may reach;
- `max_distance_bps`, where the market names one, how far beyond the closing price a guaranteed stop
  may lie;
- `stress_multiples`, where the market names them, the multiples of `min_distance_bps` at stress
  levels 1 and 2, as `level_1_bps` and `level_2_bps`. Each is in basis points of `min_distance_bps`,
  so 10000 is one times it;
- `premium_slope_milli`, where the market names one, how fast the premium rises with distance.

The minimum distance widens with the stress level, by the market's `stress_multiples`. A market that
names no multiples widens it by the size-spread multiple that the stress parameters set for the
stress level. The maximum distance widens by the same multiple as the minimum.

With `premium_slope_milli`, a stop at the minimum distance pays the rate `premium_tenth_bps`. For
each whole basis point beyond the minimum distance, rounded up, the rate rises by
`premium_slope_milli` milli-tenths of a basis point. The minimum distance is the one at the stress
level at which the stop is set. The rate is fixed when the stop is set or moved.

`weekend_margin` holds four fields. `weekend_margin_bps` is the rate. `from` is when an order that
adds risk in any market, and a withdrawal, must leave the account's equity at or above the weekend
margin requirement. `from` is two hours before the gap. `close` is when the gap starts. An account
whose equity is then below the weekend margin requirement is closed out in the market. `reopen` is
when the market reopens and its normal margin applies again.

`pre_open` names the pre-open window a market reopens through. A market enters a window for the five
minutes before each opening of its session. It also enters one for 30 minutes after the server
resumes from a rollback, as the `rollback` of [Status notice](#status-notice) records.

While the market is in the window, `open` is `false`. The market accepts orders, cancellations and
changes to take profit and stop loss levels, and nothing executes. A market order waits, listed
among the account's `orders` with `kind` `market`, and counts as a working order.

From `until`, the market reopens at its first price, called its reopening price. The waiting market
orders, and the working orders and levels that the reopening price reaches, are processed against
that price. They are processed in the order that
[the trading rules](trading-rules.md#pre-open-window-and-reopening) give. Each executes as it would
at any other price, so its spread applies. A guaranteed stop executes at its level.

A market without a price at `until` keeps `pre_open`, and `open` stays `false`, until its first
price. A window can end while the market's exchange is closed. The market then accepts no market
order, with the reason `market_closed`, and keeps `pre_open` until it reopens through its next
opening's window.

`pricing` explains a market without a price. It is read from the quotes that the engine held at its
last processed time, `as_of_ms`.

```json
{
  "priced": false,
  "unpriced": "too_few_sources",
  "as_of_ms": 1792504804100,
  "fresh_sources": 1, "min_sources": 2, "max_age_ms": 1000, "max_divergence_bps": 25,
  "sources": [
    { "source": "coinbase", "state": "counts", "last_quote_ms": 1792504804100, "age_ms": 0 },
    { "source": "kraken", "state": "delayed", "last_quote_ms": 1792504800100, "age_ms": 4000 }
  ]
}
```

`unpriced` is present only while the market has no price. Its value is one of these:

- `too_few_sources`, when fewer than `min_sources` venues have quoted within `max_age_ms`;
- `diverging`, when the fresh quotes are further apart than `max_divergence_bps`;
- `out_of_range`, when a futures market's adjusted price is outside its valid range.

`divergence_bps` gives the spread of the fresh quotes once there are enough of them. A closed market
holds no quotes, so it always shows `too_few_sources`. A client therefore reads `open` first.

Each source's `state` is one of the following:

| State | Meaning |
| --- | --- |
| `counts` | The source's quote is fresh, and it counts towards the reference price. |
| `diverging` | The quote is fresh, but it is one of the two extremes that disagree too far. |
| `stale` | The newest quote is older than `max_age_ms`, and the connection reports nothing wrong. |
| `silent` | The connection is up but has sent no fresh quote for this market. |
| `delayed` | The connection's stream runs too far behind, so its quotes do not count. |
| `down` | The connection is down. |
| `off` | The server holds the connection back, because a secret it needs has not been delivered. |
| `not_expected` | The market takes no quotes from the source now. |
| `never_quoted` | The source is expected to quote the market, and the engine holds no quote from it. |

`last_quote_ms` and `age_ms` are `null` for a source that has not quoted.

### Price history

`GET /v1/markets/{id}/marks` returns one market's reference price history, oldest first, as open,
high, low and close prices over buckets of one width.

| Parameter | Meaning |
| --- | --- |
| `resolution` | Required. The bucket width: `1s`, `1m`, `1h` or `1d`. |
| `from_ms`, `to_ms` | Only buckets that start within this window, both ends included. |
| `limit` | Entries per page, from 1 to 2000. The default is 500. |

The answer holds `market`, `resolution`, `entries`, `next` and `max_limit`. Each entry gives its
bucket's start, `ts`, its prices as decimal strings, and its `provenance`.

`log_derived` marks a bucket computed from the public log. `seeded_from_provider` marks a bucket
that the server fetched from a market-data provider's bar history, to cover the time before its log
began. The provider is not named, and the public log does not prove such a bucket. When the log
later records a price for a seeded bucket, the bucket becomes `log_derived`.

A window wider than one page continues by passing `next` as `from_ms`. A market that has no history
yet answers an empty page. While a server that has just taken over is still loading its earlier
history, the route answers 503 with `Retry-After`.

### Operating status

`GET /v1/status` tells a client whether the server is processing orders, and if not, why not.

```json
{
  "as_of_ms": 1792504804200,
  "takes_orders": false,
  "holds": [{ "cause": "trusted_time", "since_ms": 1792504801000 }],
  "trusted_time": { "state": "held", "cause": "no_sample", "last_sample_ms": 1792504740000 },
  "venues": [
    { "venue": "coinbase", "connections": 2, "state": "silent",
      "symbols": [{ "symbol": "BTC-USD", "market": 1, "state": "silent" }] }
  ],
  "unpriced_markets": [
    { "market": 1, "symbol": "BTC-USD", "reason": "too_few_sources",
      "fresh_sources": 1, "min_sources": 2 }
  ]
}
```

`takes_orders` is false while any entry of `holds` stands. Each hold names its `cause` and when the
server first saw it, `since_ms`. The causes are as follows:

| Cause | Meaning |
| --- | --- |
| `trusted_time` | The server has no recent signed time reading, or its clock is further from the latest reading than the drift limit allows. |
| `log_sync_held` | Writing a batch of commands to storage has taken more than 5 seconds. |
| `log_rollback` | A log head posted on chain is ahead of, or differs from, the server's own log, so the server has stopped processing until it restarts. |
| `trace_horizon_stalled` | The server rejected a tick, or an instruction whose catch-up it could not pause after the catch-up's first event. A catch-up is the scheduled work, such as daily rollovers, that an instruction first runs for the time since the instruction before it. The rejection came at the limit on one instruction's work, which lets a dispute over the server's log check any instruction. The limit is 2^32 steps, less 4,096 kept for the instruction's end. After a restart the server rejects the next tick in the same way and stops again, until a release raises the limit. |

A market that is reduce-only, closed or without a price rejects some orders, as `GET /v1/markets`
shows. Those rejections affect only that market's orders. None of these is a hold.
`trusted_time.state` is `starting` before the first reading, `sampled` while readings are current,
or `held` with a `cause` of `no_sample` or `drift`.

Each venue's `state`, and each of its symbols', is one of `quoting`, `stale`, `silent`, `delayed`,
`down`, `off` and `not_expected`. A venue shows the state of its worst symbol. A symbol whose market
takes no quotes counts as better than one that quotes. `connections` gives the number of connections
that carry the venue, and a symbol that two connections carry shows the better state of the two.

`unpriced_markets` lists the open markets that have no price, and those waiting past their pre-open
window for a reopening price. Each entry gives the reason and source counts of the market's
`pricing`.

While the server's time is not trustworthy, it signs nothing, so the answer to this route arrives
unsigned. A client takes an unsigned `/v1/status`, or a signed stream that closes, as a sign that
the server's time is not trustworthy, and reads the unsigned body for the cause.

### Status notice

`GET /v1/notice` returns the operator's status notice as
`{"notice": {"text": "…", "set_at_ms": 1792504800000}}`, or `{"notice": null}` when there is none.
The notice is part of the engine's state, set and cleared by signed commands in the public log, so
every server shows the same one. Its text is 1 to 280 characters of plain text, with no markup and
no links. A bare domain name is allowed, so a client must not turn the text into links.

Once the server has resumed from a rollback, the answer also holds `rollback`, the last one:

| Field | Meaning |
| --- | --- |
| `checkpoint_seq`, `checkpoint_root` | The checkpoint that the log was cut back to, by its sequence number and state root. After a promotion, it is the last instruction that the new server kept, with the state root after it. The state that the server resumed from is the state there. |
| `from_ms`, `to_ms` | The span of trading time rolled back, from the checkpoint's time to the time of the last command that the cut dropped. Every trade and request in it is undone, so an order cancelled in it may be working again. |
| `resumed_at_ms` | When the server resumed. Every market then entered a pre-open window of the length that the protocol parameters set for a rollback, 30 minutes at launch. |

A client compares its own record with its read of the account endpoint once `rollback` appears or
changes. The `notice` frames of the stream carry the same body, `rollback` included.

### Benchmark rates

`GET /v1/benchmarks` returns the benchmark interest rates that financing follows:

| Field | Meaning |
| --- | --- |
| `next_rollover` | The time of the next daily financing charge. |
| `rollover` | The time zone, `tz`, and the `hour` and `minute` at which the daily charge falls. |
| `required` | The benchmarks that the listed markets use. |
| `history` | By benchmark and date, the rate the engine has applied, as an annual fraction such as `"0.04"` for 4%. |
| `undated` | By benchmark, the rate that applies before its first dated rate, in basis points a year. |
| `protocol_version` | The version of the engine's rules under which the log runs. |

`GET /v1/benchmarks/schedule` serves the operator's benchmark worker, which signs each day's rates.
It returns `{"revision": <n>, "rollover": {…}}`. With `?after=<revision>`, the server holds the
request for up to 5 seconds until the revision changes. Each request holds one of the places that
stream connections use, so the route answers 503 `too many stream subscribers` when they are all in
use.

## Accounts

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/accounts/{address}` | An account's balance, margin, positions and working orders |
| GET | `/v1/accounts/{address}/nonce` | A signing key's next nonce |
| GET | `/v1/accounts/{address}/stake` | An address's MONKEY stake, whether or not it ever deposited |
| GET | `/v1/accounts/{address}/eligibility` | The eligibility class an account has declared |
| GET | `/v1/accounts/{address}/history` | An account's events, newest first |
| GET | `/v1/accounts/{address}/financing/{seq}` | An account's financing charges at the rollovers of one command, with their proof |
| GET | `/v1/accounts/{address}/binary-payouts/{seq}` | An account's payouts at the binary strikes one command paid, with their proof |
| GET | `/v1/accounts/{address}/proof` | A proof of an account's balance and positions |
| GET | `/v1/accounts/{address}/preview` | What a market order of an exact size would do now |
| GET | `/v1/accounts/{address}/preview/multi` | What a multi-leg order of exact sizes would do now |

Account data is public, as the log it comes from is public. None of these routes needs a signature.

### The account

`GET /v1/accounts/{address}` answers 404 for an account that has never been credited. For any other
account it returns the following fields. All amounts are in US dollars at the current reference
prices.

| Field | Meaning |
| --- | --- |
| `balance` | The account's cash, which is its deposits less its withdrawals, plus its realised profit and loss, less its fees and financing. |
| `unfinalised_deposits` | Deposits credited before the chain has finalised them, which count as margin but cannot be withdrawn yet. Absent when zero. |
| `equity` | The balance plus the unrealised profit and loss of every position. |
| `margin` | The margin requirement at each market's own bands. |
| `initial_margin` | The equity that a trade adding risk, or a withdrawal, must leave. It charges each band at the market's rate less the account's tier discount, `volume.margin_discount_bps`, which the close-out level caps. Each discounted band rate is rounded up to the basis point, and is at least the tier's margin floor. From two hours before a market's weekend gap, it also applies weekend margins, which the discount does not lower. While the protocol parameters name offset groups, it is `portfolio_margin.initial_margin`. |
| `maintenance_margin` | The equity below which the account is closed out, which is `margin` at the close-out level, or, while the protocol parameters name offset groups, `portfolio_margin.maintenance_margin`. |
| `withdrawable` | The cash a withdrawal may take now. |
| `max_leverage` | The most leverage that a position opened now could reach, with the tier's margin discount taken off the market's margin bands. It is given for every listed market except a binary strike or an option series, which take no leverage. For a knock-out market, the nearest level that the account's tier allows sets it, with the premium and the market's own band. It is zero where no level is allowed. |
| `positions` | By market, each position's signed quantity `qty`, positive for long and negative for short, and its average entry price `entry`. A knock-out position is always positive, as described under [Knock-outs](#knock-outs). |
| `orders` | By order id, each working order. It gives the order's market, side, quantity, `kind`, `reduce_only` and `client_id`, and any take profit and stop loss that it will attach. For a leg of a pair of linked orders, it also gives `link`, the other leg's order id. |
| `toxicity` | The account's toxicity `score`, and `fills`, the decayed count of trades behind the score. It also gives the `tier` that applies, or 0 for none, and `add_on_bps`, the spread that the tier adds. For a sub-account, these are its owner's figures, which trades in all of the owner's accounts move. |
| `toxicity_bps` | The toxicity score of [protocol versions](../crates/core/src/protocol/versions.rs) up to V53. Under V54 and later it is always 0. |
| `closeouts` | For each position, where its market must move for the account to fall below its close-out level, as described below. |
| `close_fees` | By market, the position's opening time, `opened_at`, and the profit fee, `fee_bps`, that closing it now would pay on a gain. `falls_at` is when that rate next falls, or `null` once it has reached the base rate. |
| `volume` | The account's volume tier and its progress, as described below. |
| `weekend_margins` | By market, for each position in a market with a weekend margin. It gives the market's `weekend_margin` fields, and `required`, the margin requirement that the account must meet over the gap at the current prices. Absent when there is none. The production trading settings give no market a weekend margin, so the production trading server leaves the field out of every account. |
| `levels` | By market, each position's `take_profit` and `stop_loss`, and for a trailing stop its `trail_bps` and the `trailing_stop` it stands at now. `guaranteed_stop: true` on a stop loss that is guaranteed. A level that is not set is left out, and the field is absent while no position has one. |
| `guaranteed_stops` | By market, the premium that each guaranteed stop would charge now on its position, in US dollars. The total is held back from `withdrawable` and counts in `initial_margin`. Absent while no position has one. |
| `knock_outs` | By market, for each knock-out position. It gives the position's `level`, the `premium` that it would pay if the level were reached, and its `margin`, the most that the position can lose. The premium and margin are in US dollars, and the level is in the market's quote currency. Both are held back from `withdrawable` and count in `initial_margin`. Absent while no position is a knock-out. |
| `portfolio_margin` | Present only while the protocol parameters name offset groups, as described below. |
| `binaries` | By strike market, each binary option that the account holds. It gives the `side` (`yes` or `no`), `contracts`, `paid_per_contract`, and `payout_if_wins` in US dollars. `sell_back` is what selling it back pays now, and is absent while the strike has no quote. Each entry also gives the strike's `symbol`, `strike` and `expiry_ms`. A binary is not a position and holds no margin. Absent while the account holds none. |
| `staked` | The account's MONKEY stake as the server mirrors it from the staking contract, in base units as a decimal string. It counts the stake, and the pending unstake until the unstake completes, less what slashes have taken. Absent while zero. `GET /v1/accounts/{address}/stake` gives the same figure for any address, as `{"account": "0x…", "staked": "…"}`, and `"0"` for an address that stakes nothing. A staker that never deposited reads its stake, and any slash of it, there. |
| `sub_account_of` | For a sub-account, its `owner` address and its `index`. Absent otherwise. |
| `sub_accounts` | The sub-accounts the account owns, each with its `index` and `account` address, in index order. Absent while it owns none. |

Each entry of `closeouts` holds `market`, `reach` and `price`. A `reach` of `at` gives in `price`
the market price at which the account would fall below its close-out level, with its other positions
held at their current prices. `due` means the account is already below the level, and `beyond` means
that no price would close it out. `price` is `null` unless `reach` is `at`. The figure is an
estimate, because a close-out may first close a position in another market.

For a position in an offset group that the account holds on both sides, the group's credit changes
as the price moves. The requirement can therefore rise or fall as the price moves one way. The
server tests 16 evenly spaced prices across the range to find where the account first falls below
its close-out level, and then narrows that price down. A dip below the level that is narrower than
their spacing, and recovers before the next price, is not seen.

`volume` holds the following fields. For an owner and each of its sub-accounts they are the owner's,
counted across all of its accounts.

| Field | Meaning |
| --- | --- |
| `tier` | The volume tier at which the account trades now. |
| `matured` | The volume counted over the last 30 UTC days, in US dollars. |
| `pending` | Volume not yet counted. Examples are the value of a position opened less than 60 seconds ago, and of a closing trade that may still turn out to be a round trip. |
| `progress` | For each tier from 0, the counted volume that the tier's daily cap admits, `capped`, and the number of days that reach that cap, `days`. |
| `best_price_bounds` | By market, where the account's first and cheapest spread band ends, in US dollars. |
| `max_resting_orders` | The most working orders the tier allows, where the tier table names a limit. |
| `requests_per_second` | The tier's request rate, where the tier table names one. |
| `fee_discount_bps`, `financing_discount_bps`, `emissions_boost_bps` | The tier's discount on the profit fee and on the financing markup, and its boost to the account's MONKEY weight, where the tier table names them. |
| `margin_discount_bps` | The share that the tier takes off every margin band of the initial requirement now, in basis points, where the tier table names one. It is the table's share, at most 100% less the current close-out level. Opening, increasing and withdrawing use the discounted bands, and a close-out uses the market's own bands. |

`portfolio_margin` is the account's requirement, set by the risk of the whole account rather than
position by position. Close-outs use this requirement.

In each offset group, the exposure on the group's smaller side, long or short, offsets as much on
its larger side. That matched exposure takes the group's credit. The credit is the matched
exposure's share of the margin, less its worst loss and the cost of closing it. The group's floor
share is the least share of that margin that the group keeps, so the credit is at most the rest.
Exposure that offsets nothing keeps its margin, so a position alone keeps its own requirement.

`portfolio_margin` holds `margin`, `initial_margin` and `maintenance_margin`, on the same bases as
the fields above. It also holds `groups`, with an entry for each offset group in which the account
holds a member. Each entry gives:

- the group's `members`;
- the loading-weighted `net_notional` and `matched_notional`;
- the matched exposure's `worst_loss`;
- the `binding_direction`, the direction in which a move hurts the unmatched exposure;
- the credit, `offset`.

An order that opens or adds to a position, and a withdrawal, must meet the portfolio
`initial_margin`. It charges each band at the rate that the account's volume tier sets, which is the
market's rate less the tier's discount, and at least the tier's floor. A position alone therefore
keeps its tier's leverage, while a hedged book can exceed it.

A group takes no credit in the initial margin while a member that the account holds cannot trade,
because its market is shut or has no price.

### Previewing an order

`GET /v1/accounts/{address}/preview?market={id}&side={buy|sell}&qty={qty}&reduce_only={bool}&level={price}`
answers what a market order of exactly that size would do now, if it were processed next and nothing
moved. It uses the same pricing and checks as an order.

`reduce_only` is optional and false by default. `level` is optional, and applies only to a buy in a
knock-out market, where it is the level that the order would name, as described under
[Knock-outs](#knock-outs). The preview leaves out screening, and leaves out an order's take profit
and stop loss.

The answer is read from the server's copy of the account, as the account endpoint's answer is, and
counts against the client's request rate like every other request. The route answers 404 for an
account that has never been credited, and 400 for a malformed address or parameter.

A market's pre-open window executes no order. In the window, the order route accepts a market order,
which waits for the reopening price, and the preview answers the same way. `waits_for_reopening`
names the end of the window, and `fill` is `null`. `equity` and the margins are the account's now,
because the price and the requirements that the fill leaves are not known until the reopening.

In the window, the preview rejects the same orders that the order route rejects while an order waits
for a price. That covers a buy in a knock-out market, which names a guaranteed stop, and an account
with no free working-order place. It does not check the minimum order notional, which the route
checks at the price that the order quotes. The preview of a multi-leg order rejects a leg in the
window, as the order does.

```json
{"seq": 4211, "account": "0x…", "market": 1, "side": "sell", "qty": "10", "reduce_only": true,
 "fill": {"qty": "10", "price": "99990.2", "mid": "100000", "spread_bps": 0, "increases": false},
 "equity": "60212.1", "initial_margin": "100000", "maintenance_margin": "50000",
 "refused": {"kind": "insufficient_margin", "equity": "60212.1", "required": "100000"}}
```

| Field | Meaning |
| --- | --- |
| `seq` | The last command processed in the state the answer read, or `null` before the first. |
| `account`, `market`, `side`, `qty`, `reduce_only` | The order previewed. |
| `fill` | The fill. It gives the quantity, `qty`, which for a reduce-only order is at most the position, and the average price, `price`, including the spread. It also gives the reference price, `mid`, the spread, `spread_bps`, and `increases`, whether the fill grows the position. `fill` is `null` when the order cannot be priced, and `refused` then says why. It is also `null` when the order waits for the reopening. |
| `equity`, `initial_margin`, `maintenance_margin` | The account's equity, initial margin and maintenance margin after the fill. The order's market is valued at `mid`, and every other market at its current price. When `fill` is `null`, these are the account's figures as it is now. |
| `level` | The `level` the request named. Absent when it named none. |
| `waits_for_reopening` | Present while the order would wait in the pre-open window for the reopening price. `until` is when the window ends, in milliseconds since the epoch. Once the window has ended, the order still waits for the first price at which the market is in its session. `refused` says whether the waiting order would be rejected. Absent when the order does not wait. |
| `knock_out` | For a buy in a knock-out market that names a level. It gives the `level`, and the `premium` that the resulting position would pay if the level were reached. It also gives the `margin` that the position would hold back, the most that it could lose. The premium and margin are in US dollars. Absent otherwise. |
| `refused` | Why the order would be rejected, as a rejection reason, or `null` when it would be executed or would wait for the reopening. |

While the protocol parameters name offset groups, whether an order is admitted can depend on its
size in either direction. For an account below its initial margin, a small order that hedges part of
a position may be rejected, while a larger one that hedges more may be admitted. A hedge that grows
past the position it offsets adds risk of its own.

Closing one leg of a hedge can be rejected, as described under closing positions. The preview
answers for one size, and the executable quotes answer only for the sizes of their steps.

### Previewing a multi-leg order

`GET /v1/accounts/{address}/preview/multi?legs={market:side:qty,...}&reduce_only={bool}` answers
what a multi-leg order of exactly those legs would do now, if it were processed next and nothing
moved. `legs` lists two to ten legs in the order's list order, each written `market:side:qty`, with
`side` `buy` or `sell`. `reduce_only` is optional and false by default.

Each leg is priced as a single order is, against the state as it stands, and is checked against the
house's exposure caps. The account's margin is then checked once, on what all the legs leave it. The
preview leaves out screening and each leg's quoted price.

The preview prices each leg against the market's stress level and the house's exposure as they are
now. The order itself prices each leg after the earlier legs have moved them. Near a house limit or
a slippage limit, the preview can therefore pass a leg that the order rejects. It can also reject
one that the order fills, as when an earlier leg frees the capacity that a later one needs.

The route answers like the order preview: 404 for an account that has never been credited, and 400
for a malformed address or parameter, or more than ten legs.

```json
{"seq": 4211, "account": "0x…", "reduce_only": false,
 "legs": [{"market": 1, "side": "buy", "fill": {"qty": "6", "price": "100010.4", "mid": "100000", "spread_bps": 1, "increases": true}},
          {"market": 2, "side": "sell", "fill": {"qty": "150", "price": "3999.6", "mid": "4000", "spread_bps": 1, "increases": true}}],
 "equity": "59000.5", "initial_margin": "62000", "maintenance_margin": "31000",
 "refused": {"leg": null, "reason": {"kind": "insufficient_margin", "equity": "59000.5", "required": "62000"}}}
```

| Field | Meaning |
| --- | --- |
| `seq`, `account`, `reduce_only` | As for an order's preview. |
| `legs` | The legs that the preview priced and that pass the house's caps, in list order, each with its `market`, `side` and `fill` as an order's preview gives it. When a leg is rejected, `legs` holds only the legs before it. |
| `equity`, `initial_margin`, `maintenance_margin` | The account's equity, initial margin and maintenance margin after every leg. Each leg's market is valued at its fill's `mid`, and every other market at its current price. When a leg is rejected, or the order is rejected as a whole before any leg is priced, these are the account's figures as it is now. |
| `refused` | Why the order would be rejected, or `null` when it would be executed. It gives the `leg` whose rejection it is, as its list index, or `null` for the order as a whole. It also gives the `reason`. |

### Eligibility

`GET /v1/accounts/{address}/eligibility` returns the class that an account has declared, with its
statement, as `{"class": "professional", "statement": "I attest that I am a professional client."}`.
Both fields are `null` for an account that has not declared. The route answers for any address.

### History

`GET /v1/accounts/{address}/history` returns an account's events from the server's history index,
newest first, as `{"events": [...], "next": <cursor or null>, "retained_from_ms": <time or null>}`.
Each event carries its `cursor`, the sequence number of the command that produced it and the event's
index among that command's events, written `<seq>:<index>`. It also carries `ts`, the time at which
the command was processed, and then the event's own fields.

`retained_from_ms` is where the history begins. The index holds every event from that time on, and
none before it. It is the time of the newest command that the index holds, less `history.retention`.
It therefore moves forward as commands arrive. It is `null` until the index holds a command. A log
younger than the retention holds no event before its first command, so its history begins there.

| Parameter | Meaning |
| --- | --- |
| `before`, `after` | Only events strictly before or after this cursor. Passing a page's `next` as `before` gives the next, older page. |
| `kind` | Only events of this `type`. |
| `limit` | Events per page, from 1 to 200. The default is 50. |

`kind` takes any of the following event types.

| Area | Event types |
| --- | --- |
| Deposits | `deposited`, `deposit_rejected`, `deposit_pending`, `deposit_held`, `custody_deposit_changed`, `custody_deposit_rejected` |
| Eligibility | `eligibility_attested`, `eligibility_rejected` |
| Orders and positions | `order_accepted`, `order_rejected`, `multi_order_accepted`, `multi_order_rejected`, `order_cancelled`, `fill`, `position_levels_set`, `position_level_triggered`, `guaranteed_stop_filled`, `position_levels_removed`, `close_out`, `bad_debt`, `write_off_repaid` |
| Financing and corporate actions | `financing`, `corporate_dividend`, `corporate_cash_in_lieu` |
| Withdrawals | `withdrawal_queued`, `withdrawal_queue_updated`, `withdrawal_approved`, `withdrawal_rejected` |
| Session keys | `session_key_registered`, `session_key_revoked`, `session_key_rejected` |
| MONKEY and staking | `emission_allocated`, `staked`, `unstaked`, `staking_rejected`, `slashed`, `distribution_allocated`, `operator_share_allocated`, `operator_share_withheld` |
| Bug bounty awards | `award_approved`, `award_paid` |
| Sub-accounts and transfers | `sub_account_opened`, `sub_account_rejected`, `funds_transferred`, `funds_received`, `transfer_rejected` |
| Senior notes | `notes_subscribed`, `notes_redemption_queued`, `notes_redeemed`, `notes_rejected` |
| Binary options | `binary_filled`, `binary_payout` |
| Refused requests | `request_refused` |

`sub_account_opened` and `sub_account_rejected` are in the owner's history only, not the
sub-account's.

Each daily rollover logs a single `financing_applied` event that covers every position it charges,
and a rollover that charges nothing logs none. The event names the time that the rollover charged
for, the number of positions and accounts it charged, and the net amount they paid. It also names
the root of a Merkle tree over each account's charges.

The history still lists each position's charge as a `financing` event. The server derives those
events from the rollover, rather than reading them from the log. It gives each one an index past
every event that the command logged, so the event's cursor sorts after them.

A binary strike's settlement works the same way. Each command that settles the strike, or pays some
of its holders, logs a single `binary_settled` event. The event names the number of holders it paid,
which is zero for a strike that nobody held. It also names the total paid to them, and the root of a
Merkle tree over their payouts.

The history lists each holder's payout as a `binary_payout` event. The event gives the `market`, the
contracts held in `qty`, positive for yes and negative for no, and the `payout` paid into the
account's cash. The server derives those events from the settlement, and gives each one an index
past every event that the command logged and past its `financing` events.

Each `binary_filled` and `binary_payout` event also carries `question`, which names the bet that the
row is on. A client can therefore show the bet after the strike has settled and left
`GET /v1/binaries`. The server keeps each strike's terms from its `binary_listed` event, for a
strike that settled before the server started, as for one that is open.

| Field | Meaning |
| --- | --- |
| `underlying` | The market whose index the bet settles on, and `underlying_symbol` its symbol, `null` when that market is no longer listed. |
| `kind` | `daily` or `weekly`. |
| `strike` | The index at or above which yes pays. |
| `expiry_ms` | The time the bet settles. |
| `listed` | Where the strike's `binary_listed` sits in the log, written `<seq>:<index>`, absent for a strike the server took from a snapshot's state. |
| `market` | The strike's market, as in the event. |

The server keeps the terms in a file. Every line of the file carries an HMAC tag under a key that
the enclave holds, chained to the line before it. A line that the host changed is therefore never
served. The server drops it, with the lines after it, and reads them again from the log.

The question reads "does `underlying`'s index settle at or above `strike` at `expiry_ms`". The row
gives the side that the holder is on. `binary_payout`'s `qty` is positive for yes and negative for
no. `binary_filled`'s `held` is the contracts held after the fill, with the same sign, and its
`side` is the order's side. `question` is `null` when the server holds no terms for the strike, as
for a strike listed before the history it keeps begins.

The index keeps events for the period that `history.retention` sets, counted back from the newest
command. That period is 30 days in production. The log keeps every event, so an older event is in
the public log and its archive, where a replay finds it. While the index is still taking the
commands that the log held when the server started, the route answers 503
`history is catching up with the log`.

### Financing charges

`GET /v1/accounts/{address}/financing/{seq}` returns the account's financing charges at each
rollover that the command at `seq` ran. Each charge comes with a proof, so a client can check it
against the public log without seeing any other account's charges. The answer holds `seq` and
`rollovers`, one entry for each rollover:

| Field | Meaning |
| --- | --- |
| `event` | Where the rollover's `financing_applied` event sits in the log, written `<seq>:<index>`. |
| `at` | The time the rollover charged for. |
| `root` | The root that `financing_applied` logs over every account's charges. |
| `proof` | The account's charges and their path to `root`, or `null` when the rollover charged the account nothing. |

A proof holds:

- the `account`;
- its `charges` in market order, each a `market` and an `amount` that is positive when the account
  pays;
- the leaf's `index` among the charged accounts, in ascending order, and their `count`;
- the `siblings`, from the leaf up.

`FinancingProof::verify` in `engine-core` checks a proof against a root, and
[`crates/core/src/financing/commitment.rs`](../crates/core/src/financing/commitment.rs) defines the
leaf and node hashes.

The route answers only once the command is durable in the log. The server keeps in memory the
charges of the newest sixteen commands that ran a rollover or paid binary holders. Sixteen commands
cover a week of rollovers and settlements, provided that each expiry is paid in one command. It
stores older charges for the period that `history.retention` sets.

The route answers 404 for a command that is not yet durable, that charged nothing, or whose charges
the server no longer holds. After a start from a daily snapshot, it also answers 404 for a command
before those that the start checked. The server proves stored charges only against the log that it
checked. A replay of the public log derives those charges again.

### Binary payouts

`GET /v1/accounts/{address}/binary-payouts/{seq}` returns the account's payout at each binary strike
that the command at `seq` paid holders of. Each payout comes with a proof, so a client can check it
against the public log without seeing any other holder's payout. The answer holds `seq` and
`settlements`, one entry for each strike:

| Field | Meaning |
| --- | --- |
| `event` | Where the strike's `binary_settled` event sits in the log, written `<seq>:<index>`. |
| `market` | The strike's market. |
| `root` | The root that `binary_settled` logs over the payouts of every holder the command paid, zero when it paid none. |
| `proof` | The account's payout and its path to `root`, or `null` when the command paid the account nothing at the strike. |

A proof holds:

- the `account` and the `market`;
- the contracts held, in `qty`, and the `payout`;
- the leaf's `index` among the holders, in ascending order, and their `count`;
- the `siblings`, from the leaf up.

`BinaryPayoutProof::verify` in `engine-core` checks a proof against a root, and
[`crates/core/src/binary/payouts.rs`](../crates/core/src/binary/payouts.rs) defines the leaf and
node hashes.

The route keeps and stores payouts as the financing route keeps and stores charges, and answers 404
in the same cases, and for a command that paid no holder.

### Proof of an account

`GET /v1/accounts/{address}/proof` returns a proof of the account's balance and positions against
the state root of the latest checkpoint.

The answer names that checkpoint's `seq` and `root`. It holds the account's leaf with its sibling
hashes, each position with its proof, and the leaf and proof of each market in which the account
holds a position. For each position, it also holds either the proof of its take profit and stop loss
levels, in `levels`, or a proof that it holds none, in `no_levels`. A proof that leaves out a
position's levels therefore fails to verify.

To check a proof, a client first checks `root` against the signed checkpoint at `seq` in the log,
then checks the proof with `AccountProof::verify` in `engine-core`. An account credited since the
latest checkpoint is not in its root yet, and gets 404 until the next checkpoint.

## Orders and positions

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/v1/orders` | Places an order |
| POST | `/v1/orders/oco` | Places two working orders of which a fill or cancel of either cancels the other |
| POST | `/v1/orders/multi` | Places market orders in two to ten markets that all fill or none does |
| POST | `/v1/orders/cancel` | Cancels one working order |
| POST | `/v1/orders/cancel-all` | Cancels every working order of an account |
| POST | `/v1/positions/close-all` | Closes whole positions in the markets named |
| POST | `/v1/positions/levels` | Sets a position's take profit and stop loss |

Every route in this section takes a signed body. The server records each request that passes its
checks as a command, and answers with that command's events, in order. Besides the events about the
request, the answer can hold other events that the engine produced at the same moment, including
events about other accounts. A market opening and a daily financing charge are examples. A client
finds its own outcome by `account` and `client_id`.

### Placing an order

`POST /v1/orders` takes the following body:

| Field | Type | Meaning |
| --- | --- | --- |
| `account` | Address | The account placing the order. |
| `client_id` | Unsigned 64-bit integer | A number of the client's choosing, returned in the events about the order. |
| `market` | Market id | The market. |
| `side` | `buy` or `sell` | The order's direction. |
| `qty` | Decimal | The quantity, in units of the market's asset, greater than zero. |
| `kind` | Object | The order type, as described below. |
| `reduce_only` | Boolean, optional | When true, the order may only reduce an existing position. The default is false. |
| `take_profit`, `stop_loss` | Decimal, optional | Each level attaches to the account's position in the order's direction after the order executes. It replaces that position's level of the same kind. |
| `trail_bps` | Integer, optional | A trailing stop, in basis points, that the position takes in place of its stop loss, as described under trailing stops. An order cannot name both `stop_loss` and `trail_bps`. |
| `guaranteed_stop` | Boolean, optional | When true, the stop loss named is guaranteed, as [Guaranteed stop](#guaranteed-stop) describes. Only a market order, in a market that offers guaranteed stops, can carry one. It cannot name `trail_bps`, and an order or levels request that marks both is refused with 400 before it reaches the log. The default is false. |
| `auth` | Object | The signature, nonce and expiry. |

`kind` is one of the following objects:

| `kind` | Fields | Behaviour |
| --- | --- | --- |
| `{"kind": "market", "quoted": "…"}` | `quoted`, the price the client was shown, and `max_slippage_bps`, optional | Executes now at the current price. The engine rejects the order with `slippage` when the execution price is worse than `quoted` by more than the slippage limit. The client's `max_slippage_bps` can tighten the market's own limit but not widen it. |
| `{"kind": "limit", "price": "…"}` | `price` | Works until the execution price, including the spread, reaches `price` or better. |
| `{"kind": "stop", "price": "…"}` | `price` | Works until the reference price reaches `price`, then executes at the prevailing price, even if that has gapped. |

An order that the engine accepts produces `order_accepted`, with its `client_id` and the engine's
`order_id`. A market order's `fill` follows in the same answer. A limit or stop order is checked
against the current price at once, so its `fill` can also follow in the same answer. An order that
the engine rejects produces `order_rejected` with its `client_id` and `reason`.

A `fill` event holds these fields:

- `account`, `order_id`, `market`, `side` and `qty`;
- the execution `price`, and the reference price at the time, `index`;
- the spread paid, `spread_bps`;
- the profit or loss it realised in US dollars, `realised_pnl`, and the `profit_fee`;
- the signed `position` it left;
- `liquidation`, which is true for a close-out.

A fill that closes part of a position also gives `hold_ms`, how long that part was held, and
`profit_fee_bps`, the rate a gain on it paid. A fill in a market quoted in another currency gives
`fx_index`, the exchange rate it was converted at.

The most common rejection reasons are these:

| Reason | Meaning |
| --- | --- |
| `access` | Screening rejected the account, with the screening `reason`. |
| `unknown_market` | No market has this id. |
| `market_closed` | The market's exchange is closed, or the market is in its pre-open window. In the window, a market order waits, and a close-all entry or a leg of a multi-leg order is rejected. |
| `no_price`, `no_fx_price` | The market, or the currency market it converts through, has no price. |
| `slippage` | The execution price was worse than `quoted` by more than the slippage limit. |
| `insufficient_margin` | The trade would leave equity below the initial margin. A trade that only reduces a position is checked only when it raises that margin, as described under closing positions. |
| `weekend_margin` | The trade would leave equity below the weekend margin that applies now. |
| `reduce_only` | The market or the order allows only trades that reduce a position. |
| `house_capacity` | The trade would take the house's exposure past its cap. |
| `close_spread_ceiling` | The spread for reversing the position would exceed the market's closing spread cap. Closing the position alone stays possible. |
| `tier_order_limit`, `too_many_orders` | The account already has as many working orders as its volume tier, or the trading settings, allow. A pair of linked orders needs two places free. |
| `trail_out_of_range` | A trailing stop's `trail_bps` is below the market's minimum distance or above 5,000. The rejection gives `bps`, `min_bps` and `max_bps`. |
| `too_many_trails` | The market already holds the most trailing stops that it allows, or its record of prices for the stop's direction is full. The trailing stops section after this table explains that record. `max` gives the limit reached. |
| `level_too_close` | A take profit or stop loss lies closer than the market's minimum distance, as described below. |
| `invalid_order` | The order cannot be accepted as written, with the cause in `reason`, such as `qty out of range` or `below minimum order notional`. |
| `invalid_nonce`, `expired`, `expiry_too_far` | The nonce or expiry failed when the engine processed the request. |

### Cancelling orders

`POST /v1/orders/cancel` takes `account`, the engine's `order_id` and `auth`, and produces
`order_cancelled` with the reason `client`, or `order_rejected` with `client_id` 0 and the reason
`unknown_order`. A cancel of a leg of [linked orders](#linked-orders) also cancels the other leg.

`POST /v1/orders/cancel-all` takes `account` and `auth`, and cancels every working order of the
account on one signature and one nonce. It produces one `order_cancelled` for each order, and an
empty array when the account has none.

### Linked orders

`POST /v1/orders/oco` places two limit or stop orders as working orders in one market, on one
signature, one nonce and one screening. Either both are placed or neither is.

The body holds `account`, `legs` and `auth`. `legs` is a list of exactly two objects. Each has
`client_id`, `market`, `side`, `qty`, `kind` and an optional `reduce_only`, as described under
placing an order, and its `kind` is a limit or a stop. A leg names no take profit or stop loss.

A breakout pair is a buy stop above the price and a sell stop below it. A pair of exits is two
reduce-only orders against a position, such as a take profit as a limit order and a stop loss as a
stop order.

Each leg is checked as an order of its own, and a rejection of either rejects the pair. The
rejection carries the `client_id` of the leg that it rejects. It carries 0 when the request is
rejected before its legs are checked, for its signature, nonce, expiry or screening.

The legs must be in the same market, and each must be a limit or a stop order. Otherwise the pair is
rejected as `invalid_order`. The pair takes two of the account's working-order places. Unless two
are free, it is rejected with `tier_order_limit` or `too_many_orders`, naming the second leg. A
reduce-only leg is clamped to the position, as a reduce-only order is when it fills.

Each leg is a working order of its own, listed in `orders` with its `link`, which is the other leg's
order id. A leg never stays working after a partial fill. When the price reaches a leg, the leg
fills in one piece, as a single order does. After the `fill`, the other leg is cancelled with
`order_cancelled` and the reason `linked`. When one price reaches both legs, the first leg in `legs`
that can fill at that price fills.

A cancel of either leg cancels both. The `order_cancelled` with the reason `client` is followed by
one with the reason `linked` for the other leg. A cancel-all cancels both legs, each with the reason
`client`.

A leg that cannot fill when the price reaches it is cancelled, and the other leg is cancelled with
it. The same holds for a leg that a share split cancels. The leg's reason is `unfillable` or
`split`, and the other leg's is `linked`. A split lists its cancels in order id order.

Both legs are placed before either is checked against the price. A leg that the price has already
reached therefore fills at once, in the same answer, and cancels the other.

### Multi-leg orders

`POST /v1/orders/multi` places market orders in two to ten markets as one order, such as a gold
against silver pair or a basket. Either every leg fills, or none does. The order takes one
signature, one nonce and one screening, and the request counts once against the rate limits.

The body holds `account`, `legs`, an optional `reduce_only`, an optional `max_slippage_bps` and
`auth`. Each leg holds a `market`, a `side`, a `qty` and `quoted`, the price that the client was
shown for it. The client works out any weights or ratios between the legs, and the engine takes each
leg's size as given.

The legs name distinct markets. A request with fewer than two legs, or a market named twice, is
rejected as a whole. A request with more than ten legs is refused with 400
`more legs than a multi-leg order has` before the signature is checked, and uses no nonce.

The legs run in the order listed, each as a market order of its own. Each leg pays what a single
order in its market would pay, including the size spread and the profit fee. The market's stress
level and the account's toxicity add-on and volume tier apply as they would to that order. Each
leg's volume counts towards the account's tier as an order's does, and there is no discount for a
pair.

One `max_slippage_bps` limits every leg, and each market's own limit caps it. With `reduce_only`,
every leg only reduces. Each leg is capped at what the account holds in its market, and a leg with
nothing to reduce is rejected.

The account's margin is checked once, after the last leg, on what all the legs leave it, under the
rules that apply to an order. A pair that adds risk must leave equity at or above the initial
margin. While the protocol parameters name offset groups, that margin credits a hedge. A pair that
only reduces is checked only when it raises the margin.

No leg is rejected for margin alone. The house's exposure caps are checked leg by leg, in list
order, and each leg sees the legs before it.

An order whose legs all fill produces `multi_order_accepted`, then one `fill` for each leg:

```json
{"type": "multi_order_accepted", "account": "0x…", "group": 4211, "legs": [[0, 90], [1, 91]]}
```

`group` is the command's sequence number, and `legs` pairs each leg's index in the request with the
`order_id` of its `fill`. Positions net per market, so a leg that trades a market the account
already holds merges into that position. A group therefore names the order that opened or closed a
leg, not a position. A client that shows a pair groups its fills by `group`, and closes the pair
with another multi-leg order sized to match.

An order that is rejected produces one `multi_order_rejected`. Its `leg` is the index of the leg
whose rejection it is, or `null` when the order as a whole is rejected, and its `reason` is a
rejection reason:

```json
{"type": "multi_order_rejected", "account": "0x…", "leg": 1, "reason": {"kind": "slippage", "quoted": "4000", "live": "3999.6", "slippage_bps": 1}}
```

A rejected order leaves the account, its markets and the house as they were. No leg fills, and
nothing that a leg changed stays.

A request that the server refuses before it reaches the log uses no nonce. Nor does one that the
engine rejects for a nonce that is not the signing key's next, or for the protocol version, which
the answer shows as `invalid_nonce` or `batch_unsupported`. Any other `multi_order_rejected` in the
log has used its nonce, including an expiry or screening rejection.

### Closing positions

`POST /v1/positions/close-all` closes the account's whole position in each market it names, on one
signature, one nonce and one screening. Its body holds `account`, `closes`, an optional
`max_slippage_bps` and `auth`. Each entry of `closes` holds a `market` and `quoted`, the price that
the client was shown for closing.

Each entry runs as a reduce-only market order for the whole position, in the order listed, with the
entry's index in `closes` as its `client_id`. An entry that cannot be executed produces
`order_rejected` with its index, and the other entries still run. A position larger than
1,000,000,000 units closes in parts, and the rest stays open.

A request that names a market twice, or names none, is rejected as a whole. The answer then holds a
single `order_rejected` with `client_id` 0 and the reason `invalid_order`, and no entry runs. A
request that names more markets than are listed is refused with 400
`more closes than listed markets` before its signature is checked.

While the protocol parameters name offset groups, closing one leg of a hedge gives up the group's
credit, and can raise the account's initial margin. An ordinary order whose trade only reduces a
position is then checked as a trade that adds risk is. It is rejected with `insufficient_margin`
when it would leave equity below the margin it raised.

To decide whether a trade raises the margin, the engine compares the requirement before and after
the trade with every group's credit kept. A trade that lowers that requirement is never checked.

That comparison can differ from `initial_margin`, which credits no group while one of its members
cannot trade. While a member of a group cannot trade, an order closing another member is therefore
checked, even though `initial_margin` falls.

These are never rejected for that margin:

- a close-all entry;
- a triggered stop or limit order whose trade only reduces a position, including one triggered as it
  is placed;
- a take profit or stop loss;
- a close-out.

A close-all of one market can therefore close a leg that an order could not. A triggered order that
turns a position around is checked on the risk it adds, as any order is. After any trade, an account
left below its close-out level is closed out in the same command.

### Take profit and stop loss

A position can carry a take profit and a stop loss. When the price at which the whole position would
close, including the spread, reaches either level, the engine closes the whole position.

An order sets levels with `take_profit` and `stop_loss`. Each level that the order names attaches to
the account's position in the order's direction after the order executes. That position keeps any
level that the order leaves out. A limit or stop order holds its levels until it is executed. A
reduce-only order cannot set levels.

`POST /v1/positions/levels` sets the levels of an existing position directly. Its body holds
`account`, `market`, `take_profit`, `stop_loss`, an optional `guaranteed_stop` and `auth`, and both
levels are optional. The position takes exactly the levels the request names, so a level that the
request leaves out is removed. The request produces `position_levels_set`, or `order_rejected` with
`client_id` 0 and one of these reasons:

| Reason | Meaning |
| --- | --- |
| `level_too_close` | A new or moved level, or a stop loss that becomes guaranteed, lies within the market's minimum distance of the current closing price. The rejection gives the `level`, the distance `min_distance_bps` and the closing price `reference`. |
| `tier_order_limit`, `too_many_orders` | The position's first level needs a working-order place, and the account has none free. A position's two levels together take one place. |
| `invalid_order` | The account has no position in the market, a level is out of range, or the market has no price to measure from. |

### Guaranteed stop

`position_levels_set` and `position_levels_removed` carry `guaranteed_stop: true` when the stop loss
they name is guaranteed, and leave it out otherwise. `guaranteed_stop: true` on an order, or on a
`POST /v1/positions/levels` request, marks the stop loss it names as guaranteed.

When the closing price reaches a guaranteed stop, the position closes at exactly the stop's level,
with no spread, and the account pays the market's premium. The engine produces
`position_level_triggered`, `guaranteed_stop_filled` and the `fill`. `guaranteed_stop_filled` names
the `level`, the `closing_price` an ordinary stop would have paid, the `shortfall` in US dollars
between the two that the house took, the `premium` and the `order_id`.

A request or order marking a guaranteed stop can be rejected with these reasons, besides those
above:

| Reason | Meaning |
| --- | --- |
| `guaranteed_stop_unavailable` | The request cannot carry a guaranteed stop. The `reason` text says why, and the list after this table gives the cases. |
| `guaranteed_stop_too_close` | The stop lies within the minimum distance, which widens with the market's stress level by the market's multiple for it. The rejection gives the `level`, the distance `min_distance_bps` and the closing price `reference`. |
| `guaranteed_stop_too_far` | The stop lies beyond the market's maximum distance. The rejection gives the `level`, the distance `max_distance_bps` and the closing price `reference`. |
| `guaranteed_stop_cap` | The stop, or the fill that adds to a position that has one, would take the house's worst-case loss on guaranteed stops past a cap. The cap is the market's or the total. The rejection gives the `scope`, `market` or `total`. |
| `insufficient_margin` | The account's equity would be below its initial requirement with the stop's premium held back. |

The cases of `guaranteed_stop_unavailable` are these:

- the market offers no guaranteed stops;
- the order is not a market order;
- no stop loss is named;
- a trailing stop is named with it;
- the market is shut or has no price, and the stop would be set or moved nearer;
- the market has a maximum distance, and is open with no price to measure it from;
- a market order naming one is placed while its market is in its pre-open window.

A request signs `SetPositionLevelsGuaranteed`, and an order `OrderWithGuaranteedStop`, when it marks
a guaranteed stop, as the table of signed requests shows.

### Knock-outs

A knock-out market is a bull or a bear market of another market, called its underlying, and follows
the underlying's price. `GET /v1/markets` names it by `knock_out`, with its `direction` and its
`underlying`.

A trader buys a knock-out to hold a position whose loss is fixed in advance. The trader names a
level when buying. The position closes at exactly that level if the price reaches it, however fast
the price moves. A bull knock-out gains when the underlying rises and its level lies below the
price. A bear knock-out gains when the underlying falls and its level lies above the price.

Every answer shows a knock-out as the trader made it. A buy is a buy and the position is positive,
in a bull market and in a bear market alike. This holds for the answer to every request that the
server processes as a command, and for the account endpoint, the history, the quote ladder and the
preview.

The house figures count a knock-out market's positions in the underlying's direction, as the house
holds them, so that a bull and a bear of one underlying net. Those figures are `/v1/house` and the
position maps. Prices, levels and profit and loss are the same whichever way a position is shown.

The stream of the public log is the exception. It carries the log as the engine recorded it. There,
the position of a bear knock-out is held as a short in the underlying, and the buy of a bear
knock-out is recorded as a sale. A replay of the log therefore reproduces the signed roots.

To open a position, send a market order with `side` `buy` that names the level as `stop_loss` and
sets `guaranteed_stop` to true. A knock-out market accepts market orders only. An order that adds to
a position names the level that the position already holds, and no request moves the level
afterwards.

The level must lie at least as far away as each of two distances:

- the wider of the guaranteed-stop minimum distance and the market's minimum level distance,
  measured from the closing reference price;
- the account's volume tier margin floor, measured from the price at which the order opens.

Each tier's margin floor comes from the volume tier table, and it is zero at every tier at launch.
An order inside the tier's floor is rejected with a message naming the tier, and so is its preview.

The level can lie no further from the price than the point at which the position's margin equals
its value. For a bear knock-out, the level can therefore be at most twice the closing reference
price.

The level is a guaranteed stop, so it also lies within the market's maximum distance, and the
minimum distance widens by the market's stress multiples. The rejections are
`guaranteed_stop_too_far` and `guaranteed_stop_too_close`. The premium rate that rises with distance
is recorded with the level, in the account endpoint's `levels`, and the preview shows the premium at
that rate.

An order that adds to a position must meet the same two distances to its level as a new position.
The first distance, the wider of the two minimum distances, is measured from the closing reference
price, as for a new position. The tier's margin floor is measured from the price at which the order
fills. The order is rejected while the held level lies nearer either price than a new level may. To
add in that case, close the position and open it again.

A `take_profit` may be named with the order, or set afterwards with `POST /v1/positions/levels`. For
a knock-out, that request cannot name a stop loss, a trail or a guarantee.

A sell only reduces a position. It closes at most what the position holds, names no level, and is
rejected when there is no position to reduce.

The account pays a premium only when the level is reached, as a guaranteed stop does. The premium is
the market's guaranteed-stop rate on the value of the position at the level, and it appears in the
`premium` of the `guaranteed_stop_filled` event.

While the position is open, the premium and the position's margin are held back from `withdrawable`
and counted in `initial_margin`. The margin is the units multiplied by the distance from the entry
price to the level. The account endpoint shows both in `knock_outs`. Closing the position, or part
of it, before the level is reached costs nothing, and the part closed is released in proportion.

`GET /v1/accounts/{address}/preview` answers a buy with the `level` it names, and gives the premium
and the margin the order would take in `knock_out`.

A request that a knock-out market does not allow is rejected with this reason:

| Reason | Meaning |
| --- | --- |
| `knock_out_unavailable` | The request breaks one of the knock-out rules above. The `reason` text says which rule. The list after this table gives the cases. |

The cases of `knock_out_unavailable` include these:

- the order is not a single market order;
- a buy is reduce-only, names no guaranteed stop loss, names a trail, or names another level than
  the position holds;
- an order that adds to a position names a held level that now lies nearer the price than a new
  level may;
- a sell has no position to reduce, or names a level;
- a level lies nearer the price than the account's tier margin floor;
- the floor is wider than the market's maximum distance;
- a bear knock-out's level lies above twice the price;
- no level that the rules allow exists at this price, for a preview;
- a levels request names a stop loss, a trail or a guarantee.

### Trailing stops

A position's stop loss can be a trailing stop instead, set by `trail_bps` on an order or on
`POST /v1/positions/levels`, in place of `stop_loss`.

For a long position, the stop stands `trail_bps` basis points below the highest index that the
market has made since the trailing stop was set, and it only moves up. For a short position, it
stands that far above the lowest index, and only moves down.

A trailing stop fires as a stop loss does. When the price at which the whole position would close
reaches the stop, the engine closes the position at that price. It produces
`position_level_triggered` with the stop's price.

`trail_bps` must be at least the market's `min_level_distance_bps`, and at most 5,000. The first
stop must lie at least the minimum distance beyond the closing price.

A position has a stop loss or a trailing stop, never both, and naming one removes the other. Naming
a trailing stop of the same `trail_bps` again leaves it as it is. A trailing stop uses the
position's one working-order place. A limit or stop order that names one attaches it, measured from
the index at the order's execution.

The index that a trailing stop follows is the one at which the market trades. A high or low made
while the market is shut, unpriced or without its FX price therefore moves no stop.

A market holds at most 100,000 trailing stops. The market records the index's new highs for the
trailing stops of long positions. It records the index's new lows for the trailing stops of short
positions. Each record holds at most 10,000 entries. A new trailing stop is rejected when the record
for its direction is full. It is still accepted when the index has reached that record's newest
entry.

A limit or stop order may find the market full when it fills, or find no valid price for its first
stop. The order then takes effect without its trailing stop. `position_levels_removed` names
`too_many_trails` or `trail_unpriceable`, and the position keeps the stop it held.

When a level is reached, the engine produces `position_level_triggered`, naming the level and the
order that closed the position, followed by that order's `fill`. Closing or reversing the whole
position, or a close-out, removes both levels with `position_levels_removed`.

### Binary options

A binary option is a yes or no bet on where an underlying's index settles at an expiry, as
[Binary options](trading-rules.md#binary-options) sets out. Each strike is a market of its own,
whose id is at least `1073741824` and whose symbol names its underlying, expiry date, `D` or `W` and
strike. `GET /v1/markets` leaves them out, and `GET /v1/binaries` lists them.

A bet is the ordinary signed `POST /v1/orders` market order in a strike's market, in whole
contracts. A `buy` adds to a yes holding, or reduces a no holding, at the yes ask. A `sell` adds to
a no holding, or reduces a yes holding, at the yes bid.

`kind.quoted` is the yes price that the client expects. A fill carries `binary_filled`. It holds the
yes `price` at which the fill executed, the change in the account's `cash`, and the contracts `held`
after it, positive for yes and negative for no.

A binary accepts market orders only, with no `take_profit`, `stop_loss`, `trail_bps` or
`guaranteed_stop`. It has no preview, no quote ladder and no position map, and each of those answers
that the market is a binary. An order that the binary rules reject produces `order_rejected` with
this reason:

| Reason | Meaning |
| --- | --- |
| `binary_unavailable` | The order cannot trade in the strike now. The rejection's `reason` says why, and the list after this table gives the cases. |

The cases of `binary_unavailable` include these:

- the strike is past its cut-off;
- the volatility level is missing or stale;
- the underlying has no index;
- the quote's spread would pass the expiry's largest;
- the quoted price moved past the order's limit;
- the order would turn a yes holding into a no holding, or the reverse;
- the order adds while the market or its underlying is reduce-only;
- the price is more than the account's withdrawable cash;
- a cap is reached.

The server records a `tick` command in its log four times a second, on its own timer. An expiry
settles in the ticks that start with the first one at or after the expiry. Its payouts therefore
arrive within one `tick` or a few.

Each `tick` pays at most 50,000 holders, in this order:

- the expiries due, by underlying, then by expiry time, then the daily before the weekly;
- each expiry's strikes, by market id;
- each strike's holders, by account.

The next `tick` goes on from the first holder left, so prices and orders are handled between them.
Until a holder is paid, the account endpoint's `binaries` still lists the holding, with its
`contracts`, `paid_per_contract` and `payout_if_wins`, and without `sell_back`. Once it is paid, the
holding is gone and the payout is in `balance`.

A `tick` carries a `binary_settled` event for each strike that it settled or paid holders of. The
event gives:

- the `average` at which the index settled, `yes` and `void`;
- the number of `holders` it paid, 0 for a strike that nobody held;
- the total `paid` to them, and the `payouts_root` over their payouts;
- `remaining`, the holders left for the next `tick`, when there are any.

A strike whose holders are not all paid stays in `GET /v1/binaries`, past its cut-off and with no
prices. Its mark values a holding not yet paid.

From the first `tick` that settles after the expiry, that mark is what a yes contract pays. It is 1
when yes won and 0 when no won, or the strike's last mark when the bets are void. Before that
`tick`, and through a `tick` whose catch-up is deferred, the strike keeps its last midpoint price.

Each holder's history lists its `binary_payout`, with the contracts and the `payout` paid into
its cash, and [Binary payouts](#binary-payouts) proves it against the root of the `binary_settled`
that paid it. The engine lists a ladder with `binary_listed` for each strike.

`GET /v1/binaries` returns the binaries as the server's durable state holds them:

| Field | Meaning |
| --- | --- |
| `now_ms` | The engine's time the answer is as of. |
| `price_tick_bps` | The price tick, in basis points of the 1 US dollar a contract pays. |
| `min_set_interval_ms` | The least time between two settings of an underlying's volatility level. |
| `underlyings` | Each underlying the protocol parameters name or that has a strike listed, with its `market`, `symbol` and `named`, whether the parameters still name it. A strike stays quotable after a notice drops its underlying, under the model it was listed with. |
| `underlyings[].volatility` | The operator's volatility level. The list after this table gives its fields. Absent until a level is set. |
| `underlyings[].vol_range` | The least and most that a new level may be now, `min_bps` and `max_bps`. They are the underlying's limits, narrowed by its steps over the last minute and the last hour. Absent while no terms or listed series name a model of the underlying. |
| `underlyings[].expiries` | Each listed expiry, with its `kind` (`daily` or `weekly`), `expiry_ms`, `cutoff_ms`, from which nothing trades, and the settlement window's `settlement_window_start_ms` and `settlement_window_ms`. |
| `underlyings[].expiries[].strikes` | Each strike's `market`, `symbol` and `strike`, and its `yes` and `no` prices, each with `bid`, `ask` and `mid` in US dollars. `tradable` says whether it trades now. When it does not, `reason` is `past_cutoff`, `no_level`, `stale_level`, `no_index`, `no_quote` or `reduce_only`. `reduce_only` means that the strike or its underlying accepts no new risk, by its own flag, every market's flag or a restriction. Only a sale of what is held then trades, and the prices are still shown. Prices are absent while the strike has no quote. `capacity` gives the whole contracts that a buy of `yes`, and of `no`, may still take under the caps. It is absent while the strike accepts no buy. |

`underlyings[].volatility` holds these fields:

- `level_bps`, the level in basis points of 1. A level of 4500 is 45 volatility points;
- `set_at_ms`, when the level was set;
- `staleness_ms`, how long the level stays usable, and `shortest_staleness_ms`, described below;
- `prices`, whether the level still prices under its model, and `prices_until_ms`, until when;
- `floor_bps` and `ceiling_bps`, the limits on the level.

`staleness_ms` and the limits are those of the model under which the underlying is quoted. That is
the parameters' model while they name it. After a notice drops the underlying, the model is the
newest one with which a listed strike was listed.

A strike keeps the model with which it was listed. `shortest_staleness_ms` is therefore the least
staleness of that model and of every listed strike's own model. To keep every strike trading, set
the level again within that time.

While `prices` is false, nothing on the underlying trades. A strike listed under a shorter staleness
stops at `set_at_ms + shortest_staleness_ms`, even while `prices` is still true.

## Sub-accounts

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/v1/sub-accounts` | Opens a sub-account |
| POST | `/v1/transfers` | Moves cash between an owner's accounts |

A wallet, the owner, may open up to 10 sub-accounts. Each holds its own cash, positions and margin,
so a close-out in one never touches another.

A sub-account's address is the address that the owner's clone of the sub-account factory takes,
`CREATE2(factory, keccak256(abi.encode(owner, index)), init-code hash)`. The owner's `sub_accounts`
field lists it once it is open. The vault pays a sub-account's exit claim to that address, and the
clone deployed there pays only the owner, as [The exit](#the-exit) describes.

The owner's wallet key signs every request for a sub-account, with the sub-account's address as the
signed `account` and the sub-account's own nonce from `/v1/accounts/{address}/nonce`. A session key
registered for a sub-account trades for that sub-account only. A sub-account's requests and the
deposits to its address are screened as its owner's, and `/v1/accounts/{address}/eligibility`
answers the owner's class for it.

A sub-account cannot withdraw. The owner moves its cash to the main account and withdraws there. A
deposit to a sub-account's address is credited to it once that sub-account is open. Until then the
deposit waits as a pending deposit, and the opening lets the server retry it.

A sub-account's standing is its owner's. The account endpoint's `volume` and `toxicity` for a
sub-account are its owner's, counted across every account of the owner. The owner alone holds the
MONKEY entitlement that its accounts' losses earn. Each account still has its own working-order
limit and request rate, at the owner's tier.

While the log records no sub-account factory, a request to either route reaches the log, and the
engine rejects it with the reason `sub_accounts_unavailable`. A server with no factory configured
records none.

### Opening a sub-account

`POST /v1/sub-accounts` takes the owner's `account`, the `index` it opens, and `auth`, signed by the
owner's own key. The index must be the owner's next, from 0. The answer is `sub_account_opened`,
with the owner's `account`, the new `sub_account` address and its `index`, or `sub_account_rejected`
with one of these reasons:

| Reason | Meaning |
| --- | --- |
| `sub_account_index` | The index is not the owner's next, which the rejection gives as `expected`. |
| `too_many_sub_accounts` | The owner already has 10. |
| `not_credited` | The owner has never been credited. |
| `sub_account_refused` | The owner is itself a sub-account, or the new address would make one. With signed requests, the server refuses a sub-account owner with 403 before the log. |
| `sub_accounts_unavailable` | No sub-account factory is recorded. |
| `access` | Screening rejected the owner, or the owner has not declared. |

### Transfers

`POST /v1/transfers` takes the source `account`, the destination `to`, the `amount` and `auth`,
signed by the owner's own key on the source's nonce. Both accounts must be the owner's: its main
account or its sub-accounts. The amount must be at least 1 USDC and at most the source's
`withdrawable`. A transfer therefore never moves a deposit that the chain has not finalised, nor the
margin that the source's positions need.

With signed requests, the server refuses a transfer that a session key signs with 401 `invalid
signature` before the request reaches the log. It refuses a destination that is not another account
of the source's owner with 400. The answer is `funds_transferred` for the source and
`funds_received` for the destination, or `transfer_rejected` with one of these reasons:

| Reason | Meaning |
| --- | --- |
| `insufficient_funds` | The amount exceeds what the source could withdraw, which the rejection gives as `available`. |
| `below_minimum_transfer` | The amount is less than 1 USDC. |
| `invalid_amount` | The amount is zero, negative or too large. |
| `transfer_target` | The destination is the source, or an account of another owner. |
| `access` | Screening rejected the owner, or the owner has not declared. |

## Funding an account

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/v1/eligibility` | Records an account's eligibility declaration |
| POST | `/v1/session-keys` | Registers a session key |
| DELETE | `/v1/session-keys` | Revokes a session key |
| GET | `/v1/access/pending/{chain_ref}` | A deposit waiting to be screened |
| GET | `/v1/access/holds/{chain_ref}` | A deposit held by screening |
| POST | `/v1/dev/deposit` | Credits an account without a chain deposit, on a server with simulated custody |

Deposits are made in USDC to the vault contract, not through the API. A deposit credits the account
that its vault event names, once the server has observed it on chain and screened it. A new wallet
sets itself up in this order:

1. It signs an eligibility declaration with `POST /v1/eligibility`. The declaration needs no
   deposit.
2. Once it has declared, it may register session keys with `POST /v1/session-keys`.
3. It deposits through the vault. The deposit is credited at its first screening after the
   declaration. A deposit made before the declaration waits, and is credited once the declaration is
   recorded.

Until a deposit credits the account, every other signed request for it, whether signed by the
account or by a session key, is refused with 403 `account has never been credited`.

### Eligibility declarations

`POST /v1/eligibility` takes `account`, `class` and `auth`. The class is `professional` or
`eligible_client`, and the signed statement is the corresponding sentence:

| Class | Statement |
| --- | --- |
| `professional` | `I attest that I am a professional client.` |
| `eligible_client` | `I attest that I am an eligible client.` |

The server screens a declaration as it screens an order. The engine records it only when the
screening evidence is verified, allowed and clear, and produces `eligibility_attested`. Otherwise it
produces `eligibility_rejected` with its reason, which uses the nonce, and the account may declare
again.

A declaration from an account that has already declared reaches the log, and is rejected with the
access reason `already_attested`. A session key's signature on a declaration is rejected with 401.

A never-credited account's declaration and session-key requests are counted against the budgets
described under [Accounts that have never been credited](#accounts-that-have-never-been-credited).
A session-key request from an account that has not declared is rejected with 403
`a never-credited account must declare first`, and the log contains a short record of the refusal.

### Deposits waiting for screening

A deposit that screening has not cleared yet stays pending and is not credited. Its
`deposit_pending` event gives the reason, such as `eligibility_required` when the account has not
declared. Other reasons are that the source classified the account or the payer as unknown, or that
the source could not be reached. The server retries pending deposits by itself.

`GET /v1/access/pending/{chain_ref}` returns one pending deposit's funding input: `account`,
`payer`, `amount` and `chain_ref`, the custody reference of the deposit.

A deposit whose account or payer screening confirms as sanctioned, or whose vault event names no
payer, is held and never credited. `GET /v1/access/holds/{chain_ref}` returns one hold's funding
input and its reason. Both routes answer 404 for a reference they do not hold.

### Simulated deposits

On a server with simulated custody, `POST /v1/dev/deposit` takes `{"account": "0x…", "amount": "…"}`
and credits the account under a new reference, after screening it as a vault deposit. The body is
not signed. On a server with no screening source, as `config/dev.toml` configures, the deposit stays
pending with the reason `source_not_configured`. On a server with real custody, the route answers
404.

## Withdrawals

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/v1/withdrawals` | Requests a withdrawal |
| GET | `/v1/withdrawals` | The public withdrawal queue |
| GET | `/v1/accounts/{address}/withdrawals` | An account's requests in the withdrawal queue |
| GET | `/v1/accounts/{address}/payouts` | An account's unpaid withdrawals and their authorisations |
| POST | `/v1/accounts/{address}/withdrawals/{nonce}/reissue` | Asks for an expired withdrawal authorisation to be signed again |

A withdrawal goes through three stages:

1. The request takes the amount out of the account's cash and joins a public first-in, first-out
   queue.
2. The queue approves requests in order, as far as the USDC that the vault holds allows. When the
   USDC runs short, the request at the head is approved in parts of at least 10 USDC, and each
   approved part has its own payout nonce.
3. The enclave signs an authorisation for each approval. On a server with real custody, it does so
   once the vault has accepted a checkpoint that covers the approval and the chain has finalised it.

The account then submits the authorisation to the vault's `withdraw` function to be paid. The vault
pays it once the challenge window of the checkpoint it proves against has passed. The window is 60
minutes at launch, counted from the checkpoint's posting.

Withdrawals and distribution claims against checkpoints younger than a day share a cap. At launch
the cap is a tenth of the sum of the vault's USDC and the payments that already count against it,
over a rolling 24 hours. Each payment counts against it for 24 to 25 hours. A payment past the cap
waits until its checkpoint is a day old.

The vault rejects an early payment with `ChallengeWindowOpen(seq, payableFrom)`. It rejects a
payment past the cap with `YoungCheckpointCapReached(seq, uncappedFrom)`. Each error names the time
from which the payment is made, and the payouts route gives both times for each authorisation.

A challenge can also hold the payment. While a challenge holds the checkpoint or an earlier one, the
vault rejects the payment with `CheckpointHeld(seq, held)`, which names the held checkpoint and no
time. Anyone who cannot get the commands a checkpoint covers can challenge it, and the hold ends
once the operator publishes those commands on chain.

### Requesting a withdrawal

`POST /v1/withdrawals` takes `account`, `amount` and `auth`, and must be signed by the account's own
key. The amount is rounded down to whole USDC base units, and must be at least 10 USDC and no more
than `withdrawable`.

The answer holds `withdrawal_queued`, with the request's `requested_seq`. It also holds any approval
that the queue made at once, as `withdrawal_approved` with its payout `nonce`, followed by
`withdrawal_queue_updated` with the amount still `remaining`. A request that the engine rejects
produces `withdrawal_rejected` with one of these reasons:

| Reason | Meaning |
| --- | --- |
| `insufficient_funds` | The amount exceeds the cash a withdrawal may take, which the rejection gives as `available`. |
| `below_minimum_withdrawal` | The amount is less than 10 USDC. |
| `invalid_amount` | The amount is zero, negative or too large. |
| `payout_unavailable` | The server cannot pay withdrawals, because its custody has no payout path. |
| `session_key_scope` | A session key signed the request. |
| `access` | Screening rejected the account. |

The server refuses a withdrawal signed for a sub-account before it reaches the log, with 403
`a sub-account withdraws through its owner's account`.

### The queue

`GET /v1/withdrawals` returns the queue in request order, and
`GET /v1/accounts/{address}/withdrawals` returns one account's requests in it. Both take `after`, a
request's `requested_seq` from which to continue, and `limit`, from 1 to 200, with a default of 50.
Both return `seq`, the last command the answer reflects, `queue` and `next`.

Each queue entry holds `account`, the requested `amount`, the `remaining` amount not yet approved,
`requested_seq` and `position`, its place in the whole queue counting from 1. The entry also holds
`ticket` when the ticket is not zero. `ticket` is the request's place in the order of enqueuing,
counting the requests already completed. Each page scans at most `limit` requests of the whole
queue, so an account's page can be empty and still have a `next`, which the client must follow.

### Payouts

`GET /v1/accounts/{address}/payouts` returns the account's unpaid approvals, oldest first, with
`seq`, `loaded`, `payouts` and `next`. It takes `after`, a payout nonce, and `limit`, from 1 to 200,
with a default of 50.

Each payout holds `nonce`, `amount` and `withdrawal`, the latest signed authorisation, or `null`
until one is signed. It also holds two times in Unix seconds. Each time is `null` until the
authorisation is signed and the server has read its checkpoint's times from the vault's checkpoint
store:

- `payable_from`: when the challenge window of the checkpoint the authorisation proves against ends.
  The vault pays it from then.
- `uncapped_from`: when that checkpoint is a day old. Until then the payment counts against the cap
  on payments against young checkpoints, and a payment past the cap waits until this time.

An authorisation lasts 24 hours from its signing, and the signing follows its checkpoint's finality
by minutes. An authorisation that waits out the cap therefore has those minutes to be paid once its
checkpoint is a day old.

Once an authorisation expires, its account asks for a new one. The new authorisation proves against
the same checkpoint as the expired one, and by then that checkpoint is normally a day old. The new
authorisation's payment then does not count against the cap. The same holds after any start of the
server, such as a restart, another member's server taking over at a daily turn, or a promotion. The
server that starts rebuilds the proof from the latest authorisation in the log.

A client compares `uncapped_from` with the authorisation's `expires_at`. Block time may run ahead of
the server's time, so an authorisation can expire before its checkpoint is a day old. It is then
signed again, as above, and pays.

As a starting server loads each unpaid approval that has been signed, it checks the proof that the
approval's latest authorisation carries. When a proof does not verify, the server proves the
approval again at the server's newest checkpoint, and the payout holds `reproved: true`. The next
authorisation then waits for that checkpoint's challenge window. Past the cap, it also waits until
that checkpoint is a day old. `reproved` is absent otherwise.

A withdrawal authorisation holds `account`, `amount`, `nonce`, `chain_id`, `vault`, `signature`,
`pq_signature`, `approved_seq` and `authorization`. The `authorization` object holds the `signer`,
its `signer_epoch`, `issued_at` and `expires_at` in Unix seconds, and the `checkpoint_seq`,
`checkpoint_root` and `siblings` that prove the approval against an accepted checkpoint. An
authorisation is valid for 24 hours.

`signature` is the signing key's ECDSA signature over the vault's EIP-712 digest of the withdrawal.
`pq_signature` is the signing key's ML-DSA-65 signature over the ASCII text `engine.hybrid.v1`
followed by the same digest, as standard base64 with padding.

The vault's `withdraw` takes both. It takes `signature` as its `signature`, and the 3,309 bytes that
`pq_signature` decodes to as its `pqSignature`. It pays only when both verify under the signer
epoch's pair. Every authorisation carries both signatures, including a reissued one.

The server may run daily operator turns with more than one member. An approval whose next signature
then waits for the log check also carries `check`, which says what will cover it. Its `waits`
field takes one of three values, and a client should treat any other value as a wait it cannot name:

- `check`: the server holds the current turn and asks another member to check the log through a
  checkpoint that covers the approval. `checkpoint_seq` is that checkpoint's sequence number. It is
  `null` while no check of such a checkpoint is due yet, as before such a checkpoint is written.
  It is also `null` while the check of an earlier checkpoint is asked for first.

  The check usually completes while that checkpoint is on its way to the vault. The approval is then
  signed as soon as the vault holds the checkpoint.
- `boundary`: nobody has taken the current turn yet, or this server does not hold it. It names the
  `turn` whose start will check the approval, and that turn's `boundary_ms`.
- `installation`: rotation is off, and the last drawn `turn` is the last turn assigned. This server
  does not hold that turn. No check that this server asks for therefore covers the approval. It
  waits for the timelock's installation of an operator, which ends the turns.

An approval stays listed until the server observes the vault's payment, so an approval that the
client has already submitted can still appear. The vault's `usedNonces` shows whether it has been
paid. A nonce missing from the list shows that the approval was paid, under two conditions. `loaded`
must be true, and the client must have followed every `next` from the first page.

`loaded` is false while a restarting server is still loading approvals, and on a server with
simulated custody. A restarting server first loads the approvals whose authorisation was still
usable or never signed. It signs new approvals once those are loaded. An approval whose
authorisation had expired is listed once its turn to load comes.

### Reissuing an expired authorisation

The server never signs an expired authorisation again by itself. The account asks for a new one with
`POST /v1/accounts/{address}/withdrawals/{nonce}/reissue`, where `nonce` is the payout nonce. The
body is not an `auth` object:

```json
{ "replaces_expires_at": 1792540800, "signature": "0x…" }
```

`replaces_expires_at` is the expiry of the latest authorisation, in Unix seconds, or 0 for an
approval that was never signed. The signature is the account's EIP-712 signature, under the usual
domain, of `ReissueRequest(address account,uint64 payoutNonce,uint64 replacesExpiresAt)`. Because it
names the authorisation that it replaces, one signature can be used only once.

The server first checks three things: that it holds the approval unpaid, that the request names the
latest authorisation, and that this authorisation can no longer be used. It refuses a request that
fails any of these before screening it.

The server then screens the request as it screens a withdrawal. It queues the approval for a new
24-hour authorisation with the same nonce, in approval order. It answers
`{"status": "queued", "resend_after_restart": true}`, and the new authorisation arrives on the
stream and in the payouts route. The queue lives in memory, so after a server restart the client
sends the same signed body again.

| Status | Meaning |
| --- | --- |
| 400 | The latest authorisation is still usable, or the request names an authorisation other than the latest. |
| 401 | The signature is not the account's. |
| 403 | Screening refused the account, with the reason. The approval stays unpaid, and the account may ask again later. |
| 404 | The server holds no unpaid approval under this nonce. The nonce is unknown, already paid, or not yet loaded after a restart. |
| 429 | The account is over its request rate. |
| 503 | The server cannot sign withdrawals now. |

## MONKEY, distributions and the exit

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/accounts/{address}/emissions` | A proof of an account's MONKEY entitlement |
| GET | `/v1/accounts/{address}/distributions` | A proof of an account's USDC distributions |
| GET | `/v1/accounts/{address}/exit` | Every proof an account needs for the vault's exit |
| GET | `/v1/monkey` | MONKEY emission, staking and distribution totals |
| GET | `/v1/monkey/activity` | The newest loss allocations, stakes, unstakes and slashes |
| GET | `/v1/monkey/distributions` | Closed distribution epochs |
| GET | `/v1/awards` | Bug bounty awards, the queue they are paid from and the cap on each payment |

### Claim proofs

`GET /v1/accounts/{address}/emissions` returns the proof of an account's cumulative MONKEY
entitlement, which `MonkeyMinter`'s `claimEmissions` takes.
`GET /v1/accounts/{address}/distributions` returns the proof of an account's cumulative USDC
distributions, which the vault's `claimDistribution` takes. Both answers have the same form.

| Field | Meaning |
| --- | --- |
| `seq`, `root` | The checkpoint the proof is against. It is the newest settled checkpoint when the server holds the account's proof there, and otherwise `accepted_seq`'s. A settled checkpoint is past its challenge window, and no challenge holds it or an earlier checkpoint. |
| `account` | The account. |
| `entitled` | The cumulative amount at that checkpoint, in MONKEY base units or USDC base units. |
| `siblings` | The sibling hashes from the root down to the account's leaf. |
| `accepted_seq` | The latest checkpoint the server has seen the vault record under the current signing key, or `null`. |
| `newest_seq`, `newest_entitled` | The newest checkpoint, and the amount it holds. |
| `claimable` | Whether the proof is against a checkpoint that the vault has recorded under the current signing key, so the vault accepts it from `payable_from`. |
| `payable_from` | When the challenge window of the proof's checkpoint ends, in Unix seconds, while `claimable` is true. Otherwise it is `null`. For a proof at a checkpoint past its window, that time has already passed. |
| `later` | Present when `accepted_seq` is newer than the proof's checkpoint and the server holds the account's proof there. It holds that `proof` and its own `payable_from`. The vault pays it, for the amount that it names, once its checkpoint is settled: from `payable_from`, or later while a challenge holds that checkpoint or an earlier one. |

The vault pays a distribution against the vault's checkpoint, and `MonkeyMinter` mints an emission
against it. Each pays the amount that a proof holds, less what it has already paid or minted the
account. The minter counts what it minted across every vault it has followed. The minter also
rejects, with `PastReleased`, a claim that would take the MONKEY it has minted past what the
emission schedule has released by the block's time.

Both reject a claim with `ChallengeWindowOpen` until its checkpoint's challenge window has passed,
and with `CheckpointHeld` while a challenge holds that checkpoint or an earlier one.
The vault also rejects a distribution claim past the cap on payments against young checkpoints, with
`YoungCheckpointCapReached`, as it does a withdrawal.

When `claimable` is true, the proof is at the newest settled checkpoint, which the vault pays now.
The proof is at `accepted_seq` instead when no checkpoint is settled. The proof is also at
`accepted_seq` when the server holds no proof of the account at the newest settled checkpoint. Its
`entitled` can be below `newest_entitled`, and a later claim pays the rest. The `later` proof lets a
client claim again once its checkpoint is settled.

A distribution claim rejected past the cap pays with the same proof from the `uncappedFrom` that its
rejection names, so the client should keep that proof. Once a later checkpoint is settled, the
server answers with a proof at that one.

When `claimable` is false, the proof is at the newest checkpoint, which the vault has not recorded
yet. The client then asks again later rather than keeping the proof. The server keeps proofs for the
128 accounts that asked most recently, from their first request. An account gets 404 until the
first checkpoint after it was allocated a share.

### The exit

If the enclave stops posting checkpoints for long enough, anyone can start the vault's exit. The
exit pays each account what it is owed, as shown by the latest settled checkpoint. A checkpoint is
settled once its challenge window has passed and no challenge holds it or an earlier checkpoint.
`GET /v1/accounts/{address}/exit` returns every proof the account needs for the exit, against the
state root of the exit's checkpoint:

| Field | Meaning |
| --- | --- |
| `seq`, `root` | The checkpoint. |
| `terms` | The vault deposit cursor and the pending and held amounts that the exit reserves, with their proof. |
| `account` | The account's leaf, positions and markets, as `/proof` serves them, or `null`. |
| `approvals` | Every withdrawal approval the account holds. The vault's `usedNonces` shows which are unpaid. |
| `queued` | The account's requests in the withdrawal queue. |
| `distribution` | The account's distribution proof, or `null`. |
| `pending_deposits` | Deposits for the account still waiting for screening, which the exit refunds to their payers. |
| `unfinalised_credits` | The account's credited deposits that were not yet final, in increasing deposit id. |

A wallet checks the proofs before keeping them. It first reads the vault's `checkpointStore()` and
checks that the store's `checkpointRoots` holds the proof's `root` at its `seq`. While the store
holds no root there, the checkpoint is still on its way to the vault, so the wallet keeps its last
checked proof and asks again later. Then it checks the proofs with the vault's `ExitVerifier`:

- `previewClaim` values what the account's equity and its matched credits register, without
  registering anything, before the exit and during it.
- Each unpaid approval and queued remainder that the exit registers adds to that amount.
- The other parts prove through `provesTerms`, `provesApproval`, `provesQueued`,
  `provesDistribution` and `provesReceipt`.

A sub-account's claim is registered and paid like any account's, to the sub-account's address.
Anyone may then call the sub-account factory's `deploy(owner, index)`, which puts the owner's clone
at that address. Anyone may then call the clone's `sweep(token)`, which pays its whole balance of
the token to the owner.

The proofs serve the exit when the exit takes the proof's `seq`. The exit takes the latest
checkpoint that is settled when the exit starts. Before the exit, the checkpoint
store's `latestPastWindow()` gives that checkpoint, and after it the vault's `exitSeq()` does.

The route proves at that checkpoint. Once the exit has started, that is the vault's `exitSeq()`.
Before then, it is the checkpoint that `latestPastWindow()` gives, which the server reads from the
vault through the server's configured checkpoint endpoint. A failed read leaves the last checkpoint
read in use. Where the server has read none, as with no checkpoint store, the route proves at the
server's latest checkpoint.

The route answers for any address, with `account` set to `null` for an account that the checkpoint
does not hold. It answers 404 before the first checkpoint. It also answers 404 while the server
holds no state at the exit's checkpoint. That happens after a restart or an upgrade, until the
exit's checkpoint is one that the server wrote since it started, and after a protocol activation. A
wallet that has already kept a checked proof keeps it through such a 404, and asks again later.

`engine exit-proof` builds the same proofs at any checkpoint from the published log, also after the
server has gone. Its `--seq` is the vault's `exitSeq()`, or the sequence number that
`latestPastWindow()` gives.

### MONKEY totals and activity

`GET /v1/monkey` returns three sections. Each section is `null` until the operator initialises it.

- `emissions`: the emission schedule and the totals allocated.
- `staking`: the MONKEY staked, the number of stakers and the unstaking cooldown.

  A log can start from another log's carried state. When the other log had MONKEY staked, the new
  log reads the staking contract's events again. While it does, `staking` holds `remirror`, which
  describes that reading. At any other time, `remirror` is `null`.

  `remirror` names `through_block`, the chain block up to which the log reads the events again, and
  `staked_total`, the total staked at that block. It also holds `read_through_block`, the block up
  to which the log has read them so far, and `blocks_left`, the number of blocks still to read. Both
  are `null` until the log has read its first range of blocks.

  Until the log has read the events up to `through_block`, the stake figures are partial and no
  staking period closes.
- `distribution`: the distribution schedule, the house's net asset value, its liquidity floor,
  `excess_usd`, and the current `epoch`. `excess_usd` is the amount the engine would distribute at
  the last account scan.

The answer also gives `seq`, `time_ms`, and where its data begins, as described under
[Where dashboard data begins](#where-dashboard-data-begins).

`GET /v1/monkey/activity` returns the newest loss allocations, stakes, unstakes and slashes, newest
first. Each entry's `type` is one of `loss_close`, `stake`, `unstake` and `slash`. A `slash` is
stake that a dispute contract took from the account, where the contract belongs to the vault that
the operator registry follows. A slash lowers the totals that `GET /v1/monkey` gives.

The route takes `limit`, from 1 to 200, with a default of 50, and `before`, an entry id from a
previous page's `next`. Ids and `next` are decimal strings. Once older entries have been dropped,
`truncated` is true and `retained_from_ms` names the time of the oldest entry held.

`GET /v1/monkey/distributions` returns the staking periods that have closed, newest first. The
answer calls each staking period an epoch. It takes `limit`, from 1 to 200, with a default of 50,
and `before`, an epoch number. Each staking period gives these fields:

- `epoch`, and the `close_seq` and `close_ms` of the command that closed it;
- `ended_ms`, the house's `nav` and the `floor`;
- `excess_usdc_units` and `allocated_usdc_units`;
- `awarded_usdc_units`, the part of the allocation paid to bug bounty awards;
- `stakers_usdc_units`, and the number of `stakers` paid;
- `operator_shares`, each operator paid a share, with its `amount`;
- `skipped`, the range of earlier staking periods for which the period's close distributed nothing.

A staking period closes only once the chain's finalised staking records have passed its end, so
`close_ms` can come well after `ended_ms`. `retained_from_epoch` names the oldest staking period
held, and `truncated` is true once older ones have been dropped.

### Bug bounty awards

A bug bounty award is approved only by a passed vote of the rotation set, at the amount that the
scale fixes for the finding's severity. An advisory is awarded once, and a second award naming an
awarded advisory is rejected when its vote applies.

Each staking period's close that distributes pays the queue of awards first, oldest award first, up
to the cap. It pays them before the operator's share and the stakers' shares. Each payment is added
to the recipient's cumulative USDC distribution, which `GET /v1/accounts/{address}/distributions`
proves and the vault's `claimDistribution` pays.

`GET /v1/awards` returns the awards as the server's durable state holds them:

| Field | Meaning |
| --- | --- |
| `cap` | The most that one staking period's close pays awards: `excess_bps` of its distributable excess, and at most `max` USDC base units. At launch these are 500 and `"50000000000"`. |
| `queue` | The awards not yet paid in full, oldest first. Each staking period's close pays from the front. |
| `paid` | The awards paid in full, oldest first. |
| `paid_total` | What staking period closes have paid awards in all, in USDC base units. |

Each award gives these fields:

- `id`, in the order in which the votes applied the awards;
- `proposal`, the vote that approved it, and its `recipient`;
- `severity`, one of `critical`, `high`, `medium` or `low`, and the `advisory` it was approved for;
- its `amount`, what staking period closes have `paid` of it, and what is still `owed`, all in USDC
  base units;
- `approved_at`, the sequenced time in milliseconds at which the vote applied it.

The `award_approved` and `award_paid` events in the recipient's history record each approval and
each payment, with the staking period that paid it.

## Senior notes

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/notes` | The senior notes' terms, totals, capacity and redemption queue |
| POST | `/v1/notes/subscribe` | Moves an account's cash into senior notes |
| POST | `/v1/notes/redeem` | Queues a redemption of an account's senior notes |

Senior notes lend USDC to the house for a coupon. A holding is a claim in USD that grows by the
coupon, raised by the holder's volume-tier boost. The house's junior equity is its net asset value
less the notes' value.

Neither the notes' value nor the junior equity counts a deposit of the house's own that the chain
has not finalised. A holding takes losses only once the junior equity is gone, and then in
proportion. Notes earn no MONKEY and no share of the house's profit. They are not margin collateral,
so an account's `equity` leaves them out.

Only a passed vote of the rotation set changes the notes' terms.
[Senior notes](trading-rules.md#senior-notes) gives the rules.

### Subscribing and redeeming

`POST /v1/notes/subscribe` and `POST /v1/notes/redeem` each take `account`, `amount` and `auth`. A
redemption also takes `whole`. Each request must be signed by the account's own key. As for a
withdrawal, a session key's signature is rejected with `session_key_scope`. Both are screened, and a
subscription needs the account's eligibility declaration.

A subscription moves `amount` of the account's withdrawable cash into its notes at par. The answer
holds `notes_subscribed`, with the holding's `claim` after it.

A redemption queues `amount` of the claim until the redemption notice has run. The answer holds
`notes_redemption_queued`, with its `ticket` and the time it is `due`. `due` is the request's time
plus the redemption notice that applies, and no earlier than the `due` of the ticket before it.

`whole: true`, or an amount of at least the claim as last accrued, takes the whole claim. A whole
redemption also takes the coupon of each staking period's end that it waits through. A client that
means the whole claim sets `whole`, because a staking period's end can accrue the claim between the
read of the account endpoint and the request.

A subscription with `whole` is refused with 400. An account with a redemption queued cannot
subscribe until the redemption is paid.

The first command at or after a redemption's `due` time pays the queue in ticket order, into each
account's cash, at a note's value then, while house cash covers it. The account's history then holds
`notes_redeemed`. It records the claim the redemption took, the note's `value`, the cash `paid` and
the `claim` left.

A request that the engine rejects produces `notes_rejected` with one of these reasons:

| Reason | Meaning |
| --- | --- |
| `notes_refused` | The notes' rules reject the request. The `reason` text says why, and the list after this table gives the cases. |
| `insufficient_funds` | A subscription exceeds the account's withdrawable cash, which the rejection gives as `available`. |
| `session_key_scope` | A session key signed the request. |
| `access` | Screening rejected the account. |

The cases of `notes_refused` include these:

- the notes are not initialised, or are closed;
- the notes have no staking to accrue their coupon at;
- the subscription is below 10 USD, or past the notes' capacity;
- the account has a redemption queued;
- the account holds no notes;
- a redemption is below 10 USD and below the claim.

### The notes

`GET /v1/notes` returns the notes as the server's durable state holds them:

| Field | Meaning |
| --- | --- |
| `terms` | The current terms, or `null` before the notes are initialised. The list after this table gives its fields. |
| `waiting` | A change of terms that a vote applied and that waits out the cut notice, with the time it `applies_at`. Present only when one waits. |
| `claims` | Every holding's claim, summed, in USD. |
| `value` | What a note is worth as a share of its claim. It is 1 while the junior equity is positive. |
| `notes_value` | The claims at that value. |
| `nav` | The house's net asset value with the notes' cash, which the exposure caps read. |
| `junior_nav` | The junior equity, which staking period closes distribute above the liquidity floor. A note's `value` uses the same figure. The text after this table gives its calculation. |
| `capacity` | The most that the claims may be now, as `coverage_bps` of the junior equity. The junior equity counts in full from the liquidity floor up. Below the floor, it counts only as far as donated house capital covers it. `capacity` is 0 while staking is not initialised. |
| `available` | What a subscription may add now. |
| `holders` | How many accounts hold notes. |
| `queued` | How many redemptions are queued. |
| `queue` | The first 100 queued redemptions in the order they are paid, each with its `ticket`, `account`, `amount`, `due` time and whether it takes the `whole` claim. An account's own queued redemption is in its holding's `redeeming`. |

`terms` holds these fields:

- `coupon_bps`, the coupon in basis points a year;
- `tier_boosts_bps`, the share that each volume tier adds to the coupon. A tier beyond the end of
  the list takes the list's last entry;
- `coverage_bps`, the multiple k of the junior equity that the claims may reach, in basis points.
  A value of 0 closes the notes;
- `redemption_notice_ms`, the wait before a redemption falls due;
- `cut_notice_ms`, the wait before a change of terms that is worse for holders takes effect.

`junior_nav` starts from `nav`, less the house's own deposits still awaiting finality, which this
page calls the house's equity:

- while the house's equity covers the claims, `junior_nav` is the house's equity less the claims;
- while the house's equity is positive but short of the claims, `junior_nav` is 0;
- while the house's equity is at or below zero, `junior_nav` is the house's equity.

`GET /v1/accounts/{address}` gives an account's holding as `notes`. It holds the `claim`,
`accrued_to`, the holding's `value` now, and the part that a queued redemption is `redeeming`.
`accrued_to` is the time to which the claim has accrued. For a whole redemption, `redeeming` is the
claim as of the request, and the coupon that the claim earns while it waits is paid too.

Every holding accrues to each staking period's end before that period's close measures its excess.
This happens in the first command at or after the period's end. After a gap of more than four
staking periods, it happens in the commands that follow. A redemption pays the claim as last
accrued, and no coupon since.

In the state tree, a holding is a position in market `4294967295`, at entry 0. That market is marked
at a note's value. An account's proof, `GET /v1/accounts/{address}/proof`, and its exit proofs
include it, and the vault's exit pays it with the account's other claims.

## The house and the operator

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/house` | The house's cash, net asset value, exposure and client positions |
| GET | `/v1/house/positions` | One market's client positions by close-out price and by profit |
| GET | `/v1/house/state` | The current trading settings, pending notices and the latest checkpoint |
| GET | `/v1/stats/series` | Time series behind the dashboards |
| GET | `/v1/operator` | The current operator key, elections and daily turns |
| GET | `/v1/operators` | The operator registry's candidates |

The house is the engine's own account, which takes the other side of every trade.

### The house

`GET /v1/house` returns the house's `cash`, `nav` and `gross_exposure` after the last command. It
also returns these figures from the server's periodic scans of every account:

- `open_interest`, the value of every client position, long and short;
- `open_positions`;
- each market's `long`, `short` and `net` client value with position counts, in `markets`.

These figures come from the latest scan, which is at most `api.stats_light_interval` old, and which
`seq` and `snapshot_ms` date. They are `null` until the first scan.

Two other figures do not come from a scan:

- `unrealised`, the house's result at the current prices, which the server reads from the engine as
  its net asset value less its cash after the last command. Each market's `unrealised` is its result
  at that market's mark;
- `volume` over the last 24 hours, from `volume_since_ms`, which the server sums from the recorded
  hourly series. The window starts no earlier than the record does. Each market's `volume` is its
  own.

`open_margin` is the sum of every account's close-out requirement. While the parameters name offset
groups, each account counts its portfolio requirement. `open_margin` comes from the latest full
scan, which is at most `api.stats_interval` old, and which `margin_seq` and `margin_snapshot_ms`
date. It is `null` until the first full scan.

`GET /v1/house/positions?market=<id>` returns one market's client positions as aggregates that name
no account, as of the latest full scan, which `seq` and `snapshot_ms` date. `market` is required.

`closeout` groups the positions, in US dollars and counts for each side. It groups them by how far
in basis points the market must move from its current price to close each account out. The distance
is estimated as each account's `closeouts` are, and each bucket gives the price at its edges.
`due_now` counts the positions already due, and `beyond_range` counts those that no move within the
range reaches.

`profit` groups the positions by their profit from entry. The bucket widths and ranges are in
`closeout_bucket_bps`, `closeout_range_bps`, `profit_bucket_bps` and `profit_range_bps`. The route
answers 503 with `Retry-After` until the first full scan.

### Trading settings

`GET /v1/house/state` returns the following fields:

| Field | Meaning |
| --- | --- |
| `seq` | The last command the answer reflects, or `null` on an empty log. |
| `params` | The current trading settings, with `seq`, the command that set them, or `null` before the first. They include `portfolio_grid`, the offset groups that close-outs read, while they name any. |
| `params_notice` | A pending change to the trading settings, with the time it takes effect, `effective_at`, or `null`. A change to the offset groups' shocks or floor shares appears as its `portfolio_grid`. |
| `listing_notices` | By market, a pending change to the market's `spread_tiers`, `margin_tiers`, `markup_bps`, `weekend_margin_bps`, `price_rules`, `min_level_distance_bps`, `guaranteed_stop`, futures `contracts` or `sources`, with `effective_at`. |
| `score_rules` | The toxicity score's fixed constants. |
| `house_loss` | The house's loss to its clients over the trailing day, `loss`, from the start of its window, `since`, and the stress `level` that the loss sets in every market. |
| `governance` | Present while votes of the operator rotation govern the settings. It names the vote contract, each passed change waiting with its `applies_at`, and each current restriction with its `expires_at`. |
| `pending_ceiling` | A pending change to a market's closing spread cap, with its time. |
| `operator_faults` | The fault proof contract, its penalty, and when each penalised member's penalty started. |
| `guaranteed_stops` | The house's guaranteed stops together: `worst_case`, their notional at their levels times each market's gap budget, in US dollars, and `cap`, the total cap it is held to. |
| `checkpoint` | The latest checkpoint, in the form the stream carries it, or `null`. |

`score_rules`, `governance`, `pending_ceiling`, `house_loss`, `operator_faults` and
`guaranteed_stops` are left out when they do not apply. The other fields are always present, and are
`null` or empty when nothing applies.

A noticed change appears in `params_notice` or `listing_notices` until it takes effect, at least
seven days after the notice, or until another notice replaces it. It can take effect only within
seven days of its `effective_at`. A notice left unused after that stays listed, and its change needs
a new notice.

### Series

`GET /v1/stats/series` returns one metric's buckets, oldest first.

| Parameter | Meaning |
| --- | --- |
| `metric` | Required. One of `nav`, `cash`, `withdrawal_queue`, `total_staked`, `total_allocated`, `cumulative_distributed`, `long`, `short`, `volume`, `financing`, `monkey_per_loss` and `distributed_per_epoch`. |
| `market` | The market, which `long`, `short` and `financing` require and `volume` accepts. Without it, `volume` covers every market. Every other metric takes no market, and a request that names one gets 400. |
| `resolution` | Required. `1m`, `1h` or `1d`. |
| `from_ms`, `to_ms` | Only buckets within this window. |
| `limit` | Entries per page, from 1 to 2000. The default is 500. |

`financing` is the net financing that the clients of a market paid at the daily rollovers in each
bucket, in US dollars, summed. It is positive when they paid the house more than it credited them,
and negative when they received more.

Each rollover counts at the time it charged for. A rollover logged under
[protocol versions](../crates/core/src/protocol/versions.rs) up to V79 is the exception. It counts
at the time of the command that applied it. A bucket with no rollover has no entry. The sum covers
the rows that the rollover charged, so a market with no open positions at a rollover has no entry
for it.

The answer names the `metric`, its `market` and `resolution`, and its `kind` and `unit`. It gives
`entries`, and `next`, the `from_ms` of the following page or `null` when the window is exhausted.
It also gives `retained_from_ms`, the start of the oldest bucket still held once retention has
pruned older ones, `max_limit`, which is 2000, and where the data begins.

The data of `financing` begins at the first command that a server recorded into it. That is later
than the other series' start when the server started from a snapshot that an older release wrote.
`[stats]` in the configuration sets how long each resolution is kept.

### Where dashboard data begins

The figures behind `/v1/house`, `/v1/house/positions`, `/v1/stats/series` and the `/v1/monkey`
routes are derived from the log and held in memory. A server rebuilds them when it starts. It
rebuilds them either from the whole log, or from a daily snapshot and the log after it. A daily
snapshot carries the figures as they stood at its checkpoint, under the enclave's signature. Either
way, the server answers as it did before the start.

A server that starts from a recovery snapshot holds only what came after that snapshot. Each answer
therefore states where its data begins: `begins_ms`, `begins_seq`, and `from_genesis`, which is true
when the data covers the whole log. The `financing` series of `/v1/stats/series` can begin later
than the rest, as that route says.

### The operator

The operator runs the trading server, lists markets and publishes benchmark rates, within the limits
that the engine enforces.

`GET /v1/operator` returns the following fields:

| Field | Meaning |
| --- | --- |
| `operator` | The key whose signed administrative commands apply now. |
| `pq_key_id` | The id of the ML-DSA-65 key that the log records beside `operator`, or `null` while the log records none. While this is set, every administrative command carries both the `operator` key's signature and this ML-DSA-65 key's signature. |
| `pending_rotation` | A key that takes over at its `effective_at`, or `null`. `pq_key_id` gives its ML-DSA-65 key's id when the rotation names one, as every election and installation from the registry does. |
| `rotation_enabled` | Whether the operator registry's elections and daily turns choose the operator. |
| `last_election` | The registry's last election, with the admin key pair it names in `admin_key` and `admin_pq_key_id`, or `null`. |
| `waiting_elections` | The elections that take effect, each at its own time, before the last one, oldest first; `pending_rotation` is the first one's. Left out while none waits. |
| `rotation_set`, `next_rotation_set` | The current rotation set and the next, with its members, each with its admin key pair in `admin_key` and `admin_pq_key_id`, and `effective_at`. |
| `turn`, `next_turn` | Today's and tomorrow's daily turns, each with the admin key pair its set named for its member, `admin_key` and `admin_pq_key_id`, and `taken`, whether its member has taken it. |
| `turns` | The turn history, newest first, as `records` with `next`, and `truncated` and `retained_from_seq` once older records have been dropped. |
| `api_hostname` | The API hostname that the registry records for the current operator, with the finalised block it was read at. Clients reconnect there after a handover. Absent when it cannot be read. |
| `enclave` | This server's enclave address, which signs every answer. |
| `signer` | The vault's signer epoch and the signing key that it names, where the server reads them. The vault starts a new signer epoch each time that it installs a signing key. |

The turn history takes `before`, a sequence number from a previous page's `next`, and `limit`, from
1 to 100, with a default of 20. Each record is one turn assignment read from the chain, with the
admin key pair its set named in `admin_key` and `admin_pq_key_id`. A turn that the engine rejected
when it came due keeps its record, with `refused` set and `applies_at` null.

`GET /v1/operators` lists the operator registry's approved candidates, at most 100, in registration
order. Each candidate gives these fields:

- its address, `admin_key`, and `admin_pq_key_id`, the PQ key id of the admin key's ML-DSA-65 key,
  which the candidate registered with both halves;
- `enclave`, `self_bond`, `release`, `registration`, `api_hostname` and `handover_endpoint`;
- `votes`, `eligible`, and `role`, which is `candidate`, `elected` or `operator`.

The answer also gives the registry's settings and totals. It gives the current operator, the named
operator and any pending election, each with its `admin_key` and `admin_pq_key_id`. It gives any
open proposals of the parameter vote, and the finalised block at which the server read all of these.

The server reads the registry every `api.operators_interval`, 60 seconds by default. The route
answers 404 on a server that does not read a registry. It answers 503 before the first read, or once
the last read is too old.

## Attestation and the log archive

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/v1/health` | Answers `ok` while the server runs |
| GET | `/v1/attestation` | The enclave's attestation |
| GET | `/v1/attestation/collateral` | The processor vendor's certificates and revocation list for the attestation |
| GET | `/v1/archive/{file}` | The log archive's manifest, or one completed log segment, or a redirect to the bucket's object that holds it |
| GET | `/v1/archive/snapshots/{file}` | The daily snapshots' manifest, or one daily snapshot, or a redirect to the bucket's object of it |

None of these answers is signed, and `/v1/health` answers the text `ok`.

### The attestation

`GET /v1/attestation` returns the attestation the enclave produced when it started:

| Field | Meaning |
| --- | --- |
| `provider` | The kind of enclave, or `mock` for a simulated one. |
| `enclave_address` | The address of the enclave's signing key, which signs every answer, checkpoint and withdrawal authorisation. |
| `config_sha256` | The SHA-256 hash of the configuration file the server loaded. |
| `tls_public_key_sha256` | The SHA-256 hash of the TLS certificate's DER-encoded SubjectPublicKeyInfo. |
| `pq_public_key` | The enclave's ML-DSA-65 public key, 1,952 bytes as standard base64, whose signature every answer carries. |
| `encryption_key` | The enclave's X-Wing public key, 1,216 bytes as standard base64, to which clients wrap their requests. |
| `bundle` | The bytes the processor's report binds, from which the fields above are read. |
| `report_data` | The 64 bytes of report data in the processor's report. |
| `quote` | The processor's signed report. |

The bundle is 169 bytes, in this order:

- the ASCII text `engine.attestation.v3`, in 21 bytes;
- the enclave address, in 20 bytes;
- the configuration hash, in 32 bytes;
- the TLS key hash, in 32 bytes;
- the PQ key id, in 32 bytes, which is the keccak-256 hash of the 1,952 bytes of `pq_public_key`;
- the encryption key id, in 32 bytes, which is the keccak-256 hash of the 1,216 bytes of
  `encryption_key`.

Report data bytes 0 to 32 are the SHA-256 hash of the bundle, and bytes 32 to 64 are zero.

A verifier checks the quote and recomputes the bundle's hash. It compares that hash with the report
data, and reads the fields from the bundle. It then checks that the keccak-256 hash of
`pq_public_key` is the PQ key id, and that the keccak-256 hash of `encryption_key` is the encryption
key id. `engine verify-attestation` runs these checks, and prints the address and both key ids. A
simulated enclave's quote never verifies.

A 137-byte bundle that starts with `engine.attestation.v2` ends after the PQ key id, and binds no
encryption key. An earlier release attests such a bundle. Every verifier still accepts one, so the
attestations of earlier signing keys still verify. A client that wraps its requests rejects one.
Otherwise a party in between could serve an earlier v2 attestation of the same keys, and the client
would send its requests unwrapped.

A 105-byte bundle that starts with `engine.attestation.v1` and ends after the TLS key hash binds no
ML-DSA key. Every verifier rejects one, so a server cannot drop the ML-DSA half by serving an
earlier v1 attestation of the same address.

### Collateral

`GET /v1/attestation/collateral` returns the processor vendor's certificate chain and revocation
list for the attestation's quote. It serves a verifier that cannot reach the vendor itself. The
answer holds `vcek`, `intermediate`, `root` and `crl` as hexadecimal DER, and `fetched_at`, the time
by the host's clock at which the server fetched them.

The verifier still checks the chain against a vendor root that it pins itself, so the server cannot
forge it. The route answers 404 for a quote that has no collateral, such as a simulated one. It
answers 503 with `Retry-After` until the first fetch succeeds.
`engine verify-attestation --collateral` takes this document in place of the vendor's service.

### The log archive

The log is stored in segment files. `GET /v1/archive/manifest.jsonl` returns the manifest, with one
JSON line for each completed segment:

```json
{"file": "00000000000000000000.jsonl", "first_seq": 0, "last_seq": 999, "bytes": 568962, "sha256": "f02d…"}
```

`GET /v1/archive/{file}` returns one completed segment that the manifest lists, as JSON lines. A
file that the manifest does not list answers 404. The segment still being written is not in the
archive, and the stream carries it instead. `engine replay` verifies a downloaded archive, and the
server checks each segment against the manifest before serving it.

A server with an archive bucket keeps the log there as well as on its host. The bucket holds the
log in ranges below a checkpoint that the vault has finalized, and in tails from that checkpoint to
the vault's latest checkpoint.

A listed segment that the host no longer holds answers 308. Its `Location` is the bucket's object
for the range of 10,000 sequence numbers that holds the segment's first sequence number. The server
does not relay the object. A server without a bucket answers 500 for a listed segment that its host
no longer holds.

The bucket holds the log in these ranges, not in the server's segments. Range `k` holds sequence
numbers `k × 10,000` to `k × 10,000 + 9,999`. It sits at
`log/<chain id>/<vault>/<first sequence number, 20 digits>.jsonl.zst` under the bucket's public URL.
Each object holds, in log order, the lines of every entry whose sequence number its range covers,
compressed with zstd.

The redirect's target sits beside every other range's object, so a reader derives each key it needs
from the sequence numbers it needs. The segment's bytes are its lines in the objects of the ranges
that hold its sequence numbers, and they match its manifest line. The bucket holds the ranges below
a checkpoint that the vault has finalized. A 404 for one of these keys therefore means that the
object is missing, not that the log ends there.

The bucket also holds the tails of the server's checkpoints, from the vault's finalized checkpoint
on, including the vault's latest. Each tail sits at
`log/<chain id>/<vault>/tail/<sequence number, 20 digits>-<root>/`, with the root as the vault's
`latestRoot` gives it.

A tail holds the ranges from the first range that the bucket lacked to the checkpoint's own range.
Each sits at its first sequence number's key, as a range does. The checkpoint's own range ends with
the checkpoint's entry.

With the vault's `latestSeq` and `latestRoot`, a reader takes the ranges until the first that the
bucket lacks, then the tail's ranges from there. The bucket alone therefore holds the log through
the vault's latest checkpoint. `engine replay` reads the log this way with
`--log <public URL>/log/<chain id>/<vault>/ --seq <latestSeq> --state-root <latestRoot>`.

`engine exit-proof` reads it with the exit's checkpoint in place of the latest. Once the exit has
started, that is `--seq <exitSeq> --state-root <exitRoot>`. Before the exit, it is the sequence
number and root that the checkpoint store's `latestPastWindow()` gives.

### Daily snapshots

A server configured with `[daily_snapshots]` keeps the engine's state at the first checkpoint it
writes on each UTC day. The day is set by the sequenced time of the instruction that the checkpoint
covers.

A server writes snapshots only for the UTC days on which it writes checkpoints. A member of the
rotation set writes checkpoints only while it is the operator, so it writes snapshots only for those
days. A member's manifest can also list a snapshot that its server fetched from another server to
start from. An auditor can combine the snapshots of several servers, since a replay checks each
against the log.

`GET /v1/archive/snapshots/manifest.jsonl` returns their manifest, with one JSON line for each
snapshot:

```json
{"file": "00000000000008190311-0000000001.json", "seq": 8190311, "index": 1, "ts": 1795219200412, "root": "0x5e1c…", "bytes": 440817152, "sha256": "9b07…"}
```

`seq` and `index` are the offset of the checkpoint's entry in the log, which names the file. `ts` is
its sequenced time, and `root` is its state root.

`GET /v1/archive/snapshots/{file}` returns one listed snapshot as a JSON object, with these fields:

- `schema`, which is 4, and `offset`;
- `checkpoint`, the checkpoint entry as the log holds it;
- `engine`, the engine's state, and `state`, the SHA-256 of `engine`'s bytes as the file holds them;
- `carried`, what a replay of the log holds after the checkpoint besides the engine;
- `history`, the dashboard record and the chart history's anchors at the checkpoint, with the root
  over its frozen copy's rows;
- `signature`, `pq_public_key` and `pq_signature`.

The snapshot is signed over a digest. The digest is the keccak-256 of these values, in order, with
every number big-endian:

- `engine.daily-snapshot.v3`;
- the chain id as 8 bytes, and the vault's 20 bytes;
- `seq` as 8 bytes, and `index` as 4;
- the root's 32 bytes, and `state`'s;
- the SHA-256s of `carried`'s and `history`'s bytes as the file holds them;
- the 32-byte PQ key id of the enclave's ML-DSA-65 key, the keccak-256 of `pq_public_key`'s 1,952
  bytes.

`signature` is the enclave key's 65-byte ECDSA signature over the digest, in hex. `pq_public_key` is
the ML-DSA-65 public key in base64. `pq_signature` is its ML-DSA-65 signature, in base64, over the
text `engine.hybrid.v1` followed by the digest. A verifier takes `pq_public_key` only when its id is
the one it expects of the signing key, as the vault's signer epoch names it.

Older snapshots have fewer fields:

- A snapshot of schema 3 has neither `pq_public_key` nor `pq_signature`. Its ECDSA signature covers
  the tag `engine.daily-snapshot.v2` and the fields before the key id.
- A snapshot of schema 2 also has neither `carried` nor `history`. Its signature covers the tag
  `engine.daily-snapshot.v1` and the fields up to `state`.
- A snapshot of schema 1 is unsigned. It has neither `state` nor `signature`.

A file that the manifest does not list answers 404, and so does every request to a server without
`[daily_snapshots]`. The server checks each snapshot's length and hash against the manifest before
serving it.

A server with `[archive]` uploads each snapshot to the bucket as soon as it is published, under
`snapshots/<chain id>/<vault>/<file>`, with its bytes as the file holds them. The server removes a
snapshot from its host once two things hold. The bucket holds it, and it is timestamped more than
`daily_snapshots.local_window`, 30 days, before the newest. The server keeps the newest such
snapshot. The manifest keeps listing every snapshot.

A listed snapshot that the host no longer holds answers 308. Its `Location` is the bucket's object
of it, whose length and hash are those of its manifest line, and the server relays none of it. A
server without a bucket answers 500 for a listed snapshot that its host no longer holds.

`engine replay --snapshots <URL>` downloads every listed snapshot at or before the log's last
checkpoint, through the server and the bucket it redirects to. `engine replay --snapshots` takes a
snapshot only under three conditions:

- the snapshot is at a checkpoint that the log holds, equal to the snapshot's own;
- the root of the snapshot's state is that checkpoint's root;
- the replay of the log before it ends in that state.

It skips, and names, a snapshot of a checkpoint that the log does not hold. A rotation member with
an empty copy starts its replica from a snapshot only when two things hold. The snapshot's signature
must cover the snapshot's state. The key that signed the snapshot must be the key that signed the
snapshot's checkpoint, as the vault recorded that checkpoint.

## The stream

`GET /v1/stream` opens a WebSocket that carries the public log: every command with its events, every
checkpoint, and every withdrawal authorisation, each message once and in offset order. A connection
can also carry signed frames, executable quotes, the operating status and the status notice.

### Parameters

| Parameter | Meaning |
| --- | --- |
| `from` | Starts at the first message of this sequence number. `from=0` is the whole log. |
| `after` | Resumes after this offset, the `offset` of the last message received. |
| `signed` | `1` sends each message in a signed frame, with heartbeats. It requires `challenge`. |
| `challenge` | 64 hexadecimal characters of fresh randomness, which every frame is signed under. It requires `signed=1`. |
| `status` | `1` also sends the operating status. It requires `signed=1`. |
| `notice` | `1` also sends the status notice. It requires `signed=1`. |
| `heads` | `1` also sends each log head that the enclave signs while it holds a daily operator turn. It requires `signed=1`. |
| `version` | `2` sends version 2 frames, which name the history they come from. `1`, the default, sends version 1 frames. `2` requires `signed=1`. |

Without `from` or `after`, the stream starts with the next message. With either, it reads the log
from storage from that point, then continues live. `from` and `after` together are refused with 400,
as is any other value that breaks the rules above.

A server may hold only the newest segments of the log, with the older ones in the archive. A `from`
or `after` that falls before the first sequence number that the server holds is refused with 400,
naming that sequence number and the archive. The client then reads the earlier part from
`/v1/archive/{file}` and resumes with `after`.

A connection that falls behind reads from storage again rather than being dropped. Its read from
storage may reach a segment that the server's host no longer holds, as when the server keeps only a
window of the log. The connection is then closed with a reason naming the archive. The client reads
on from `/v1/archive/{file}` and resumes with `after`. A connection that stops reading for
`api.send_timeout` is closed, and the client resumes with `after`.

### Messages

Each message carries its `offset` and a `type`:

| `type` | Content |
| --- | --- |
| `command` | `seq`, and `ts`, the time at which the command was processed. `cmd` is the command, tagged by its own `type`, followed by `events`. `seal` is the enclave's signature over the command, its events and the entry before it. A seal with an `epoch` is in the `engine.command-origin.seal.v2` format, which also signs the command's sequence number and that vault signer epoch. |
| `checkpoint` | A signed checkpoint. The list after this table gives its fields. |
| `withdrawal` | A signed withdrawal authorisation, in the form the payouts route gives it. |
| `pq` | The signing key's ML-DSA-65 seal over the commands through `seq`. It gives its `signer` and `domain`, the `link` of the command seal chain, and the cumulative command `prefix` after that command. `previous` is the sequence number that the signing key's seal before it names, absent for its first seal. `signature` is the base64 signature over the text `engine.hybrid.v1` and the seal's digest. The seal may follow commands after the one that it names. |
| `mac` | The enclave's journal MAC at the end of a batch, `tag`, in hex. It covers its place in the log, the command seal chain's link, and the bytes of every line since the `mac` line before it. Only the enclave can check it. A client copies it, and every line, as it is. |
| `signer` | A signing key's ML-DSA-65 public key in base64, `pq_public_key`, before its first seal in each segment of the log. A client takes it only under the key id it expects of the signing key, from an attestation. |

A `checkpoint` message holds these fields:

- `seq`, and the state `root` after the command at `seq`;
- `signature`, the enclave's ECDSA signature, and `signer`, its signing key;
- `domain`, the chain and vault that the checkpoint commits to;
- `deferred_withdrawals`, present and true while withdrawal signatures wait for custody to confirm
  this checkpoint.

A server that posts its checkpoints to the vault also gives three more fields. `parent` is the
vault's checkpoint that this one extends. `pq_signature` is the enclave's ML-DSA-65 signature, as
standard base64 with padding, over the ASCII text `engine.hybrid.v1` followed by the same digest
that `signature` signs. `v3` is what the `engine.checkpoint.v3` digest signs beside the other
fields:

- the cumulative command `prefix` after `seq`;
- the `stamp` of the command at `seq`, in milliseconds;
- the `inputs` digest, which is zero;
- the signer `epoch`;
- the `assignment`, with `turn`, `position`, `release` and `generation`. While no turn runs, the
  turn and the position are zero, and the release and the generation are those that the trading
  server's keys are sealed in. A trading server with no sealed keys, such as a development
  server, names zeros for all four;
- the `seal_link` after the command at `seq`;
- the `points` root. A prefix point is a sequence number with the cumulative command prefix after
  it. `points` is the root over the prefix points from `parent`.

The vault's checkpoint store accepts the checkpoint only when both signatures verify under the pair
of its signer epoch.

The first command in a log has `seq` 0. A command message looks like this:

```json
{"offset": "16:0", "type": "command", "seq": 16, "ts": 1795006113530,
 "cmd": {"type": "house_capital", "amount": "10000000", "chain_ref": "genesis"},
 "events": [{"type": "house_capital_moved", "amount": "10000000", "nav": "10000000"}],
 "seal": {"domain": {"chain_id": 31337, "vault": "0x…"}, "signer": "0x…", "signature": "0x…", "epoch": 1}}
```

### Signed frames

With `signed=1`, every message is sent inside a frame that the enclave signs:

```json
{"v": 2, "n": 0, "time": 1792504804200, "msg": "<the message as a JSON string>", "sig": "0x…", "pq": "…"}
```

`n` counts the frames on the connection from 0, and `time` is the server's time in milliseconds.
`msg` is the message as a JSON string, so that the signed bytes survive decoding. `sig` is the
enclave's ECDSA signature, as `X-Engine-Signature` carries it, over the keccak-256 hash of the
following values, in this order:

1. The ASCII text `engine.frame.v1`.
2. The chain id, as an unsigned 64-bit big-endian integer.
3. The vault's address, 20 bytes.
4. The connection's challenge, 32 bytes.
5. The SHA-256 hash of `GET`, a zero byte, and the path and query of the request that opened the
   connection.
6. The previous frame's digest, or 32 zero bytes for frame 0.
7. `n`, as an unsigned 64-bit big-endian integer.
8. `time`, as an unsigned 64-bit big-endian integer.
9. The SHA-256 hash of `msg`.

Because each frame names the one before it and the request that opened the connection, a frame fits
only in its own place on its own connection. A client closes the connection at the first frame that
fails to verify.

**Chain points.** Some frames also carry `pq`. It is the enclave's ML-DSA-65 signature over the text
`engine.hybrid.v1` and the same digest, as `X-Engine-Signature-PQ` carries it. Since each digest
hashes the one before it, a frame with `pq` is a chain point that confirms itself and every frame
before it on the connection.

The server places a chain point on every heartbeat and on its `close` frame. It also places one on
the first message frame after a second, 128 frames or 64 KiB of messages have passed since the last
chain point.

A message of 64 KiB or more goes alone. The server first sends a bare chain point over the frames
before it, as described below, and the message's own frame is a chain point. However slow the
client's link, no frame therefore waits behind a long transfer for its point. The server never holds
a frame back to wait for a chain point.

A client may show a frame as soon as its ECDSA signature verifies, and holds it as confirmed once a
chain point covers it. The client requires chain points because the attestation it verified names
the ML-DSA key, never because the frames carry them.

The client closes the connection when a `pq` does not verify. It also closes it when the oldest
frame that no chain point has confirmed waits too long for one. The wait is too long once it passes
the server's heartbeat interval plus 2 seconds, on the client's own monotonic clock. It is also too
long once 512 frames have passed.

The client checks that deadline on a timer as well as on each frame. A connection that falls silent
while it holds an unconfirmed frame is therefore closed too. When a connection ends, the frames
after its last chain point remain unconfirmed.

A bare chain point is a chain point over the last frame the server sent, outside any frame:
`{"type": "point", "n": <n>, "pq": "…"}`. The signature covers that frame's digest, which already
holds its time.

The server sends a bare chain point before a long message, as above. It also sends one when its time
stops being trustworthy. It can then sign no new frame, so its bare point leaves no frame
unconfirmed while it cannot sign.

A client routes each message by its top-level `type` before it reads it as a frame. `point` is a
bare point, `log_head` is a bare log head, and anything else is a frame.

After a connection ends, a client resumes with `after` set to the offset of the newest log message
that a chain point confirmed, the verifier's confirmed offset. It replaces whatever it showed after
that offset with what the new connection sends, and treats a resent message that differs from the
one it showed as a failed connection. A client that resumed after the last message it showed would
never see the unconfirmed ones again, so none of them would ever be confirmed or contradicted.

**Version 2 frames.** With `version=2`, every frame is a version 2 frame, which names the history it
comes from as a [version 2 answer](#version-2-answers) does:

```json
{"v": 3, "n": 0, "time": 1792504804200,
 "head": {"epoch": 1, "turn": 0, "position": 0, "seq": 905, "prefix": "0x…"},
 "msg": "<the message as a JSON string>", "sig": "0x…", "pq": "…"}
```

`head` gives the signer epoch, the turn and position, and the log head's sequence number and
prefix, chosen as for an answer. Its digest is the keccak-256 hash of the following values:

1. The ASCII text `engine.frame.v2`.
2. The chain id, the vault, and the five fields of `head`, as values 2 to 8 of the answer's digest.
3. The keccak-256 hash of values 4 to 9 of the version 1 frame digest, concatenated in that order.

Chain points, bare points and deadlines work as for version 1 frames. A client that opened the
connection with `version=2` refuses any frame that is not version 2 or names no `head`. While the
server has no head to name, it signs no frame and closes the connection, as it does when its time
stops being trustworthy.

A version 2 frame is evidence in the same way as a version 2 answer. A frame at a chain point
carries both signatures. So does the frame that a bare chain point covers, with the bare point's
`pq`. A frame that no chain point signs carries only its ECDSA signature. A conflict that it shows
strikes the epoch but pays nothing.

`engine verify-frames` checks a saved connection, one frame or bare point a line, under the key from
`--attestation` or `--pq-key`. `--arrivals <file>` gives the arrival of each saved line, frame or
bare point, in milliseconds on one monotonic clock. The file holds one arrival a line, in the order
of the saved lines, and the deadline is checked against them. `--heartbeat-interval-ms` gives the
server's heartbeat interval, 5,000 milliseconds by default.

Without `--arrivals`, only the chain points and the 512-frame budget are checked.
`engine verify-frames` prints
`verified: <count> frames, n 0 to <last>, signed by 0x… and ML-DSA key 0x…; confirmed through n <c>`,
followed by `, n <first> to <last> unconfirmed` when the saved connection ends after its last chain
point.

With `--answer-version 2`, `engine verify-frames` takes only version 2 frames. It ends its line with
`; the last names` and the history that the last frame names, with that frame's inner hash.

The server sends a heartbeat frame when the connection opens, and then at least every
`api.heartbeat_interval`. The interval is 5 seconds by default, never less than 1 second, and never
more than 5 seconds, the most that a client that does not know the interval allows. The heartbeat's
message is `{"type": "heartbeat", "head": "<seq>:<index>"}`. Its `head` is the last message the
server has stored, or `null` before the first.

A client treats the stream as stale when no heartbeat has arrived for about two intervals.

The server may end a connection itself, as when it stops. If it can still sign, its last frame is
then `{"type": "close", "reason": "…"}`, a chain point. It then closes the connection. While the
server's time is not trustworthy, it cannot sign a frame. It then closes the connection without one,
and the client resumes it with `after`.

The exception is a connection with `heads=1` on a server that holds a daily operator turn. That
connection stays open, skips its heartbeats, and receives each log head bare, outside a frame,
since a head carries its own signature.

With `status=1`, the connection receives the body of `GET /v1/status`, with `"type": "status"`, at
the start and whenever it changes. With `notice=1`, it receives the body of `GET /v1/notice`, with
`"type": "notice"`, in the same way. Both are checked every `api.quote_interval`.

With `heads=1`, the connection also receives each signed log head as a `log_head` message, which
members of the operator rotation relay. It carries the head, its signer epoch, `epoch`, its ECDSA
`signature` in hex and its ML-DSA-65 `pq_signature` in base64. The ML-DSA signature signs the head's
digest. The ECDSA signature signs that digest bound to the ML-DSA signature's keccak-256, so a
member takes a head only when both verify.

### Executable quotes

A signed connection can ask for one account's executable quotes, the prices at which its orders
would be executed now. The request names the account by address and needs no signature, because
account data is public. The client sends a text message:

```json
{"op": "quotes", "account": "0x…", "markets": [1, 2]}
```

The list may name at most `api.quote_max_markets` distinct markets, four by default, and no more
than four in a production build. Sending the message again replaces the subscription, and an empty
`markets` ends it. The connection then receives one quote message per market, in signed frames, and
a new one for each market whose quote has changed. The server reads quotes only after the log has
moved, and at most once every `api.quote_interval`, 100 milliseconds by default.

```json
{"type": "quote", "account": "0x…", "market": 1, "open": true, "reduce_only": false,
 "stress_level": 0, "toxicity_bps": 0, "mark": "100000",
 "ask": [{"qty": "…", "price": "…"}], "bid": [{"qty": "…", "price": "…"}], "close": null}
```

`ask` is what a buy pays and `bid` what a sell receives, each a list of steps by size. An order
takes the price of the first step whose `qty` is at least its own. That price is the worst of two
things: the average price for an order of the step's whole size, and the same for each step before
it. So no smaller order pays more, but for rounding to a unit.

There is a step at the top of each spread band that the account would reach, and a last step at the
largest order that the account can open.

In a knock-out market the quote is the trader's. `ask` is the price of a buy, and `bid` is the price
of a sell that only reduces. `close` sells a position shown as positive.

A step that the account cannot open carries `declined`, with the reason `insufficient_margin`,
`weekend_margin` or `house_capacity`. A step's `declined` is the answer for an order of exactly the
step's size.

While the protocol parameters name offset groups, a step's answer does not determine the answer for
every size between two steps. An order between two admitted steps can then be declined, and an order
between two declined steps can be admitted. The order's own preview, described under the account
routes, then gives its answer.

An order sent with a step's price as `quoted` and a slippage limit is executed if nothing has moved.
It is rejected with `slippage` if the price has moved by more than the limit. `toxicity_bps` is the
spread that the account's toxicity adds to every price in the message.

`close` is the side, quantity and price of closing the account's whole position, or of 1,000,000,000
units of a larger one. It is `null` when the account holds no position. It carries `declined` when
an order that closes the position this way would be rejected for margin. A close-all request for the
market would not be rejected for that margin. When the market has no price, `unavailable` gives the
reason as a rejection reason, and `ask` and `bid` are empty.

A quote does not include screening, so an order can still be rejected by screening at its quoted
price. A subscription that the server cannot serve, such as one for an account never credited, an
unknown market or too many markets, receives `{"type": "quote_error", "error": "…"}` and no quotes.
Without `signed=1`, the server ignores what the client sends.

### Wrapped quotes

A signed connection can send its quote request wrapped to the enclave's encryption key, as a binary
WebSocket message. Like a wrapped request, the message carries a fresh answer key. Its HPKE `info`
is the ASCII text `engine.wrap.stream.v1` followed by the six suite bytes, as
[The format](#the-format) describes.

Once the server has read that message, it sends every frame of the connection wrapped to that answer
key, as a binary message. This includes the log's messages, heartbeats, bare chain points and the
signed close. Frames that the server sent before it read the message still arrive as text. After the
first binary frame, every frame is binary.

Each wrapped frame opens to the frame's JSON text, which the client verifies as any signed frame.
The frames' HPKE `info` is the ASCII text `engine.wrap.frames.v1`, the six suite bytes, and the
encapsulation of the client's first message.

Every frame after the first wrapped message is wrapped, not only the quotes. Each frame's digest
covers the frame before it. A frame sent in the clear after a wrapped one would therefore let a
party in between test guesses at the wrapped frame.

The client sends each later quote request wrapped in the same exchange. In each direction, messages
open only in the order in which they were sent. The server closes the connection, and gives the
reason in the WebSocket close frame, in these cases:

- a binary message does not open, or opens to something other than text;
- a text message follows a wrapped one;
- a quote request is longer than `api.max_body_bytes`, wrapped or not;
- with `api.require_wrapped` set, the first quote request arrives unwrapped.

## Operator routes

`POST /v1/admin` takes the operator's signed administrative commands, which `engine admin` sends.
Its body is `{"command": {…}, "auth": {…}}`, where `command` is an administrative command tagged by
`action`, and `auth` holds the operator key's signature over the `AdminRequest` type, its nonce and
its expiry. The answer is the command's events, ending in `admin_applied` or `admin_rejected` with
the reason.

A command can reach the limit on one instruction's work that the `trace_horizon_stalled` hold
describes. The server then rejects it. The command takes its sequence number and changes nothing
else. Its answer is a single `trace_horizon_refused` event.

The server refuses these requests, and none of them reaches the log:

- a command that only the server may issue, with 400;
- a signature that is not the operator's, with 401;
- an expired request, with 400;
- a nonce other than the operator's next, with 409.

Browsers can never call the route.

The operator's key is a pair once the log records the id of its ML-DSA-65 key (FIPS 204), the
keccak-256 hash of the key's 1,952-byte public key. The server records the id from
`operator.pq_public_key` in its configuration. From then on, `auth` must also carry `pq`, the
signature of the operator's ML-DSA-65 key:

```json
"auth": {
  "nonce": 7,
  "expires_at": 1792540800000,
  "signature": "0x…",
  "pq": { "public_key": "…", "signature": "…" }
}
```

| Field | Meaning |
| --- | --- |
| `pq.public_key` | The operator's ML-DSA-65 public key, as `operator.pq_public_key` holds it. It is 1,952 bytes, in standard base64 with padding. |
| `pq.signature` | The ML-DSA-65 signature, in the pure variant with an empty context. It signs the 16 bytes of the text `engine.hybrid.v1`, followed by the 32-byte EIP-712 digest that `signature` signs. It is 3,309 bytes, in standard base64 with padding. |

The server checks `signature` first, and then `pq` under the key whose id the log records. It
refuses with 401 `invalid signature` a request that carries no `pq`, or a `pq` that is not a valid
signature by that key. It refuses any `pq` in the same way while the log records no id. A `pq` whose
values are not base64 of those lengths does not match the request, and is refused with 422.

The engine checks both signatures again when it applies the command, so a replay of the log rejects
the same requests. `rotate_operator` names the new key's `address`. Once the log records the id, it
also names the new ML-DSA-65 key's `pq_key_id`. Before then, the server refuses with 400 a
`rotate_operator` that names a `pq_key_id`, and the command never reaches the log.

The operator may do the following:

- list a market or change its specification;
- change the trading settings after notice;
- publish benchmark rates;
- raise a market's stress level;
- make one market or every market reduce-only;
- set or clear the status notice.

No administrative command can stop a client from reducing or closing a position in a market that
is open and has a price.

`POST /v1/standby/vouch` lets a member of the operator rotation obtain the operator's vouch for its
standby key, which the member then registers with the operator schedule. The request carries the
member's quote, and the answer is the vouch, signed with both halves of the enclave's key. The route
answers 404 on a server that does not vouch, and 400 naming the cause when it refuses. Trading
clients never call it.

The request also names the standby key's ML-DSA-65 public key in `pq_public_key`, in standard
base64. The quote binds that key's keccak-256 with the standby key. A request that names no such
key does not parse, as when the member runs a release without hybrid member messages.

The answer has these fields:

- `voucher`, the address that signed;
- `voucher_pq_public_key`, its ML-DSA-65 public key in standard base64;
- `vouch`, the 65-byte ECDSA signature as `0x` hex;
- `pq_vouch`, the ML-DSA-65 signature in standard base64.

Both signatures sign the schedule's `engine.standby-vouch.v2` digest. On chain, an ML-DSA-65 key is
kept in an expanded form, its blob, as the code of two contracts in the key store. The digest names
these values:

- the chain, the vault, the registry and the schedule;
- the candidate, and the standby key's address;
- the keccak-256 of the standby key's ML-DSA-65 key;
- the code hashes of that key's two blob halves, as the key store records them;
- the release that the quote proves;
- the request's nonce and expiry.

The ML-DSA-65 half signs `engine.hybrid.v1` followed by the digest. A vouch is worthless for any
other pairing of the key. The schedule rebuilds the digest from the key and from the code hashes
that the registration carries. Once the schedule stores the key's blob, it requires the key store to
record those code hashes for the key.
