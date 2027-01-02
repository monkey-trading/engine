<!-- prose-check -->
# Security model

This page states what each component of monkeytrading guarantees, and then its known limits. The
[security policy](../SECURITY.md) explains how to report a vulnerability, what is in scope, and when
a report counts as a new finding. A report that rests only on a limit stated here is not a new
finding.

At launch, one organisation, the launch operator, fills every role that the system is built to
share. The page
[Spreading trust beyond the launch operator](spreading-trust.md) says what that means for a trader.
It also describes the stages, each marked by conditions rather than dates, by which the project
intends to share those roles.

- **Trading:**
  - [Signed requests and answers](#signed-requests-and-answers)
  - [Account screening](#account-screening)
  - [Trading rules and the operator's bounds](#trading-rules-and-the-operators-bounds)
  - [Price feeds](#price-feeds)
- **The log and custody:**
  - [The published log](#the-published-log)
  - [The log's archive](#the-logs-archive)
  - [Deposits](#deposits)
  - [Withdrawals and the exit](#withdrawals-and-the-exit)
  - [The challenge window and the cap](#the-challenge-window-and-the-cap)
  - [Replay disputes](#replay-disputes)
  - [Holds and availability challenges](#holds-and-availability-challenges)
  - [Price challenges](#price-challenges)
  - [Sub-accounts](#sub-accounts)
  - [The vault's governance](#the-vaults-governance)
  - [MONKEY staking and distributions](#monkey-staking-and-distributions)
  - [Binary options](#binary-options)
  - [Senior notes](#senior-notes)
  - [The move to a new vault](#the-move-to-a-new-vault)
- **The enclave:**
  - [The enclave and its keys](#the-enclave-and-its-keys)
  - [The enclave's clock](#the-enclaves-clock)
  - [Public certificates](#public-certificates)
  - [Post-quantum cryptography](#post-quantum-cryptography)
- **Operator rotation:**
  - [Elections and daily turns](#elections-and-daily-turns)
  - [The seed relay](#the-seed-relay)
  - [The log check before withdrawals](#the-log-check-before-withdrawals)
  - [Liveness and promotion](#liveness-and-promotion)
  - [Fault proofs](#fault-proofs)
  - [Input counters](#input-counters)
  - [Challenge bonds](#challenge-bonds)
  - [The log watcher](#the-log-watcher)
  - [Parameter votes](#parameter-votes)
- [Development settings](#development-settings)

The operator runs the trading server, and signs its administrative instructions with the operator's
key. A node, in commands, configuration keys and output, is a running trading server.

This page uses these terms:

- **Engine.** The engine is the deterministic program that applies the trading rules to each
  instruction.
- **Trading server.** The trading server sequences instructions into the engine, serves the API and
  publishes the log.
- **Sequencer.** The trading server's sequencer is the part that timestamps each instruction and
  applies it to the engine in order. Where this page means Arbitrum's sequencer, which orders that
  chain's transactions, it says so.
- **Genesis.** A log's genesis is its first instructions, which set up its starting state, such as
  its markets and parameters.
- **Enclave.** An enclave is a protected area of a server, whose memory the host machine cannot read
  or change. The trading server runs inside one.
- **Attestation.** An attestation is a report, signed by the processor, that names the code that an
  enclave runs and the keys that it holds. Anyone can check it against a release manifest.
- **Log and replay.** The log is the published record of every instruction that the trading server
  processes, with the events that each produced. To replay the log is to run its instructions again
  through this repository's code, and to check that they produce the signed state. The tip of a log,
  or of a copy of it, is its newest instruction.
- **Session key.** A session key is a short-lived key that an account registers. The session key can
  then sign orders and cancellations without the account's wallet signing each one.
- **Nonce.** A nonce is a number that a signed request carries once, so that the request cannot be
  executed twice.
- **Stream frame and chain point.** A frame is one message on the API's WebSocket stream. A chain
  point is the enclave's ML-DSA-65 signature that covers every frame before it. It travels with a
  frame, or alone as a bare point.
- **Operators.** A candidate is an operator registered for election. A rotation set is the group of
  elected candidates, its members, among whom the daily turns rotate. A standby key is a key that a
  member's enclave seals, which a promotion can install as the vault's signing key. A standby is a
  trading server that follows the operator's signed stream into a copy of the log, so that it can
  take over.
- **Operator registry.** The operator registry is the contract that records the candidates, elects
  the operator or the rotation set, and names the operator in office. A candidate's admin key is a
  pair of keys that signs its administrative instructions while it is the operator. The pair is an
  address and an ML-DSA-65 key.
- **Handovers.** At a handover, the holder is the enclave that holds the keys, and the successor is
  the enclave that takes them. An admission is a signed approval of a successor's standby key.
- **Self-bond.** A self-bond is the MONKEY that an operator candidate stakes on itself.
- **Custody quorum.** The custody quorum is the set of at least three independent RPC providers that
  the configuration names. The trading server acts on a read made through the quorum only when a
  strict majority of them agree on it. [Deposits](#deposits) describes how they vote. Some reads go
  instead to the checkpoint endpoint, which the trading server trusts for the vault's state, as the
  sections below say.
- **Fence.** The operator's enclave fences itself when, by its own clock, a promotion could soon
  replace it. While it is fenced, it signs no response, log head or instruction.
- **Latch.** The `LogHeads` contract latches an assignment when it records the first log head posted
  under that assignment. The latch shows that the turn's member has taken the turn.
- **Journal MAC.** A journal MAC is a message authentication code that the enclave writes into its
  own log. Only the enclave can check it.
- **`pq` seal.** A `pq` seal is a log entry in which the signing key signs, with ML-DSA-65, every
  command up to the one that it follows.
- **Clean seal.** A command's clean seal is a `pq` seal that follows the command with no command
  between.
- **Blob.** An ML-DSA-65 key's blob is the expanded form of the key that the on-chain verifier
  reads.
- **Cut notice.** The senior notes' cut notice is the wait before a change of their terms that is
  worse for holders takes effect.

A log written under an earlier protocol version replays under that version's rules. Where a limit
applies only to such a log, it says so, and the
[version list](../crates/core/src/protocol/versions.rs) describes each version. A log moves to a
later protocol version through an activation, a command in the log after which the later version's
rules apply.

## Signed requests and answers

Every request that acts for an account must carry the account's EIP-712 signature, or the signature
of a session key that the account registered. Such requests include an order, a cancellation and a
withdrawal. The engine accepts no contract signatures. A contract wallet therefore trades through a
key that it funds with the vault's `depositFor`.

The enclave signs every API response that a client relies on with both of its attested keys, ECDSA
and ML-DSA-65. A client accepts the response only when both signatures verify, as
[post-quantum cryptography](#post-quantum-cryptography) describes. The signatures cover the request,
the response, and a challenge that the client chose. A client that sends a fresh challenge can
therefore tell a forged, replayed or substituted response from a genuine one.

The enclave signs only while its clock is within the limit of its trusted time, which it takes from
public Roughtime servers.

On a stream connection opened with `signed=1` and a challenge, the enclave numbers and chains every
frame. The client can therefore also tell when a frame was dropped, repeated or taken from another
connection. The enclave signs each frame with ECDSA, and signs the chain with ML-DSA-65 at chain
points. A client holds a frame as confirmed only once a chain point covers it.

A client may ask for version 2 answers and frames. These also name the history they come from: the
signer epoch, the operator turn the enclave holds, and a log head's sequence number and cumulative
command prefix. A key that shows a client another history than the published log therefore signs
evidence against itself.

Any checkpoint, log head, or other version 2 answer or frame of its epoch that names another prefix
at the same sequence number proves the conflict ([fault proofs](#fault-proofs)).

Known limits:

- Anyone between a client and the trading server can delay or drop traffic, and signatures cannot
  prevent it. The stream's signed heartbeats let a client detect it.
- A signature binds a response to the bytes of the request and challenge it answers, not to one
  delivery of them. Someone in between can send the trading server a copy of a request, or open a
  copy of a stream connection, and the trading server answers each copy. A rejection can therefore
  answer a second copy of a request whose first copy was executed.
- Before a client shows a rejection of a request that changes state, it must confirm the rejection
  with a signed read of the account under a fresh challenge. Such requests include an order, a
  cancellation and a withdrawal. The account's next nonce does not show whether the request was
  executed, because a request rejected for its expiry also uses its nonce.
- A response to a request sent without a challenge can be replayed as the response to another such
  request.
- These responses are unsigned:
  - a browser's preflight;
  - a rejection by the origin check, the rate limiter or the body read;
  - a rejection of a malformed `X-Engine-Challenge` or `X-Engine-Version`;
  - a version 2 response while the trading server has no log head to name;
  - every response while the trading server's clock is not within the limit of trusted time;
  - every response while the operator's enclave is fenced before a possible
    [promotion](#liveness-and-promotion).
- While responses are unsigned, a signed stream connection closes. A connection that carries
  [log heads](#the-published-log) stays open, and sends the heads without frames.
- The attestation, its vendor collateral, the public archive and the health check are unsigned.
  The vendor collateral is the processor vendor's certificate chain and revocation list that verify
  the attestation. These are unsigned because they prove themselves or carry nothing to rely on.
- The time that a response carries is the trading server's clock, which signed Roughtime readings
  discipline, as [the enclave's clock](#the-enclaves-clock) describes. It is signed only while it
  lies within `time.max_drift` of trusted time, which is 15 seconds in production. It is therefore
  accurate to that limit.
- A contract account cannot sign a request, so it cannot trade, withdraw or declare its eligibility.
- A deposit made for a contract account is never credited, because the account cannot declare its
  eligibility. It stays pending, and the [exit](#withdrawals-and-the-exit) refunds it to its payer.
  A report of this alone is not a new finding.
- Outside a turn with other members, the log head that a version 2 answer or frame names trails the
  newest command by up to about 5 seconds. During such a turn, the head trails by up to the
  schedule's heartbeat interval, which is 140 seconds at launch. After a pause, it can trail more.
- A version 2 answer or frame proves a conflict only against a signed artefact at its sequence
  number.
- A version 2 answer or frame whose content is false but which names the true history proves
  nothing.
- A version 2 answer or frame names only a head at which the enclave could sign a log head itself.
  During a turn with other members, that is the newest sequence number a member confirmed. Clients
  therefore hold no evidence at a sequence number that the trading server's own heads could not.
- A host that rolls the log back below a head that a version 2 answer named, and restarts the
  enclave on it, makes the enclave sign a second history. A client's answer then proves the fault,
  as a log head would. Outside a turn, no member is named, so the strike pauses but slashes nothing.
- A log written before requests were signed replays its unsigned requests. A log written before
  account screening keeps the authorisation rules it recorded. In a log from before eligibility
  declarations, a balance credited to a contract account can be recovered only through the exit.

### Wrapped requests

TLS ends inside the enclave, but a party that holds a certificate the client trusts can still read
the traffic. Such a party may be a proxy that inspects TLS with its own root, the holder of a
wrongly issued public certificate, or malware on the client's device. `engine ct-watch` finds a
wrongly issued public certificate after the fact. It cannot see a private root, which appears in no
Certificate Transparency log.

A client therefore wraps each request to the enclave's attested encryption key, an X-Wing key pair.
X-Wing combines X25519 with ML-KEM-768. A wrapped request carries its method, path, challenge and
body, and a fresh key for the answer.

The enclave opens the request and handles it as an unwrapped request. It then wraps the whole
answer, including the signatures, to the client's fresh key. The signatures cover the plaintext
exactly as they do for an unwrapped request. [The API reference](api.md#wrapped-requests) gives the
format.

The enclave generates the encryption key, seals it with its other keys, and hands it to the next
release with them. A member that takes over from a failed operator, and a trading server started
with new keys, serve a new key. The attestation binds the key's id, so a verified attestation
identifies the key. A client wraps only to a key that a verified attestation identifies.

On a signed stream connection, a client may wrap its quote request. Every frame after it is then
wrapped too. Each frame's digest covers the frame before it, so a frame in the clear after a wrapped
one would let a party test guesses at the wrapped frame.

Known limits:

- A party that reads the traffic still sees when each request is sent and the client's IP address.
  It also sees the size of each request and answer, rounded up to a multiple of 256 bytes.
- The public log records every order with its account and the time at which it was processed. A
  party that compares those times with a device's requests can link the device to an account.
- A party in between can refuse a wrapped request, for example with a 400 in the clear. A client
  that wraps must never send the request unwrapped instead, whatever the server's setting.
  `api.require_wrapped` stops only clients that do not wrap at all.
- A party that records a wrapped request can send it again, and the enclave runs it again. A signed
  request's nonce stops a second order, cancel or withdrawal from taking effect. The answer to the
  copy is wrapped to the client's answer key, which the party does not hold.
- Requests, and a stream connection's later quote requests, are wrapped to the enclave's encryption
  key. A party that records them and later learns that key can read them. It cannot read the answers
  or the stream frames, which are wrapped to a fresh key for each exchange.
- An attestation of a release from before the encryption key, a v2 bundle, still verifies and
  identifies no key. A party in between can serve such an attestation of the same signing keys. A
  client that wraps must reject an attestation that identifies no encryption key.
- A wrapped request that does not open under the enclave's key is rejected with a 400 that is
  neither wrapped nor signed. The enclave has no key to wrap that rejection to.
- The attestation, which a client reads before it has a key to wrap to, travels in the clear. So do
  a stream connection's frames before the client's first wrapped message.
- The operator's `engine admin` pins the enclave's TLS key, so a party in between cannot read its
  calls. It also wraps them where the attestation identifies a key, so that a server with
  `api.require_wrapped` set accepts them.
- Wrapping does not hide a request from the enclave's host, which sees when and how much each client
  sends.

### Logged refusals

In [protocol version](../crates/core/src/protocol/versions.rs) `V126` and later, the trading server
logs each refusal of a signed request that changes no state. It logs such a refusal as a short
record. The record contains the account, the signing key's address, the nonce, the expiry, the kind
of request and the digest that the signature covers. The digest is the EIP-712 hash that the
signature covers, under the domain of the trading server's chain and vault.

The engine finds the record's reason from its own state at the record's timestamp. It reads the
nonce, the account's credit and declaration, and the request buckets and setup budget that it stores
in its state. A replay therefore checks each such refusal, and a replay dispute settles a refusal
that the engine's rules do not give.

A request whose refusal changes state reaches the log in full, and its refusal uses its nonce. Such
requests include an expired request on its next nonce and a request signed by a revoked or expired
session key. A request that found no screening slot is one too. It carries a failed screening, which
the engine rejects.

Known limits:

- The trading server rejects some requests with nothing logged, and a replay cannot show those
  refusals. They are these:
  - a body that the route cannot accept, rejected before its signature is recovered;
  - a request whose signature recovers to no key that may sign it;
  - a request on a nonce that the signing key has already used, which the log's own nonces prove;
  - a request over the rate limit on its client's address;
  - a never-credited wallet's request over its client's share of the fresh-account budgets, which
    [Account screening](#account-screening) describes;
  - a declaration from a never-credited wallet whose deposit is pending, over its client's rate for
    such declarations;
  - a copy of a request that is still being screened;
  - a request past the refusal allowance. The allowance is 1 record a second for each credited
    account, 1 a second for all accounts that have never been credited, and 10 a second in all.
- The trading server decides the rate refusals by request buckets of its own, which count each
  request as it arrives. A request over them is logged as a short record. The engine logs the record
  with no reason when its own bucket still contains a token.
- A record logged with no reason shows that the trading server rejected the request for a reason
  that the engine does not give. The record changes nothing in the state but the refusal allowance.
- The host asserts some reasons that the engine cannot check. These are a screening source's
  failure and the lack of a screening slot, which the request carries as its screening evidence. A
  replay accepts such a refusal, so a host can use these reasons to reject a request it wants to
  censor.
- A record reveals that the key signed a request of its kind for the account at that nonce. Its
  digest also lets anyone test a guess at the request's other fields, by hashing the guess. A
  request with few possible values, such as a declaration or a cancel, is therefore revealed in
  full.

## Account screening

Before an account's first deposit is credited, or its first order is accepted, the account must sign
an eligibility declaration. These requests each need a fresh decision of the screening source that
the log records:

- declarations;
- orders and requests to close positions;
- withdrawals and payout reissues.

The decision is about the account and the client's network address. It must be signed by the
authority that the log records, and it must name the account.

The engine accepts a decision only while its observation time is within the recorded freshness
limit of the timestamp that the trading server gives the request. The observation time may be no
older than that limit, and no more than a second later than that timestamp.

The trading server keeps one decision for each account and client, and attaches it to each of that
pair's requests while it is fresh. The trading server identifies a client by its network address, or
for IPv6 by that address's /64 prefix, as the API's rate limits do. The trading server asks the
source again before the decision runs out, for a pair that sent a request within the limit.

A deposit's decision instead names the deposit that it screens, and backs only that deposit. A
deposit from a payer confirmed as sanctioned is held uncredited, and the trading server publishes
the evidence for the hold.

A request's decision proves that the recorded source classified the account and a client address as
the decision says. It proves this at an observation time within the limit before the request's
timestamp. Unless the decision names the request, it does not prove that the source was asked about
that request. This has three consequences:

- A change in the source's classification reaches an account's requests only when the trading
  server next receives a decision for it. Examples are a new sanction, or a client in a restricted
  region. Until then, the earlier decision keeps backing the account's requests, for at most the
  limit after its observation time.
- The host can delay or drop the trading server's calls to the source. It can therefore hold back a
  newer decision for as long as it delays or drops those calls.
- A decision to reject is reused in the same way. An account therefore stays rejected until the
  trading server receives a newer decision, and the source is not asked again on each of its
  requests.

A log written under protocol versions up to V84 binds each request's decision to that request, as
the [version list](../crates/core/src/protocol/versions.rs) describes.

Known limits:

- A deposit for an account that has not declared stays pending and uncredited until the account
  declares. Meanwhile the trading server re-screens it only for a confirmed sanction.
- When the source returns an unknown classification or fails, the deposit stays pending and
  uncredited, and the trading server retries it automatically. The retries are limited in rate, not
  in number.
- A wallet can declare and manage its session keys before its first deposit. A wallet with no funds
  can therefore add to the public log and to the state. What it can add is limited by the
  fresh-account rate budgets, not by the cost of a deposit.
- Each client address holds a share of the shared fresh-account budget that is smaller than the
  whole. A client with several addresses can still exhaust the shared budget, and new wallets are
  then rejected until it refills. A wallet with a pending deposit declares outside those budgets,
  against a budget of its own.
- The API's screening slots are shared in the same way. They limit the calls to the source that the
  trading server makes, both when a request finds no fresh decision and when the server refreshes
  one.
  - Each account and each client address holds at most its share.
  - A production trading server has at least 68 slots for each second of the source's timeout.
  - A reserve of the slots goes only to requests that the account's current state shows can reduce
    risk, one at a time for an account. Such requests include closing a position the account holds,
    or withdrawing cash it has.
  - Refreshes never take the reserve, nor the last slot outside it.

  A client with enough addresses and credited accounts can still hold every slot while the source is
  answering. At the production values, with a source that takes its full 2 seconds, that is 68
  accounts behind 34 addresses. Two of those accounts must hold a position or withdrawable cash.
- The trading server keeps decisions for at most 50,000 pairs of an account and a client at once.
  Past that, a request from a new pair waits for the source each time, as no decision is kept for
  it.
- A hold for a confirmed sanction has no automatic release or refund.
- Jurisdiction screening uses the address of the connection's peer. Behind a configured pass-through
  proxy, it uses the client address in the proxy's PROXY protocol header. The host's network
  supplies both addresses, so neither is protected against a host that relays or translates client
  connections.
- The log carries no client address, so a replay cannot check which address a decision was made for.
  The trading server attaches a decision only to requests from the client that it asked the source
  about. That is the same address, or for IPv6 an address in the same /64.
- No check in the engine establishes that a decision was attached to the client that the source was
  asked about.
- The engine checks the source's signature, freshness and subject, but it trusts the source's
  classifications. Their correctness rests on the source's provenance, which no check in the code
  establishes.
- The local screening source fixture is synthetic. A trading server with real attestation rejects
  its published signing key.

## Trading rules and the operator's bounds

The engine applies the trading rules as code. The house, the engine's own account, takes the other
side of every trade. The operator's key can move a trading setting only within the limits below,
which the engine enforces. While [parameter votes](#parameter-votes) govern, a vote takes the place
of a notice, within the same limits, and a fast-path vote can tighten some settings at once.

Sequenced time, used below, is the timestamp that the trading server gives each instruction it
processes. A notice can be used from its time until seven days after it, in sequenced time. After
that, a change that it names needs a new notice. No notice therefore stays armed for the operator to
use at a moment of its choosing.

The [trading rules](trading-rules.md) explain the trading terms used below. In brief:

- A spread band is a range of trade sizes with its own spread. A margin band is a range of position
  sizes with its own margin rate, the share of a position's value that the account must hold.
- The mark is the price at which the engine values open positions.
- A basis point (bps) is a hundredth of a percent.
- A markout is how far the reference price moves in the seconds after a trade. The toxicity score
  is built from markouts. Its tiers set the extra spread that an account pays as its score rises.
- A market's closing spread cap is the most spread that closing a position in that market can pay.
- A stress level is a step by which the engine widens spreads when prices move fast or the house's
  risk rises. The house loss trigger raises it when the house's loss to its clients over the
  trailing day passes a threshold.
- The financing markup is the charge above the benchmark rate that a position pays for each day
  that it is held.
- The profit fee is a share of the realised profit on a winning trade. It falls along the fee curve
  as the position's holding time grows.
- An account's volume tier follows its trading volume over 30 days, and sets its spreads, margin
  floors and limits.
- A reward period is the ten-minute period over which the engine allocates MONKEY emissions.
- An option series is a call or a put on one underlying, at one strike and one expiry.
- An offset group is a set of markets whose positions can offset each other under portfolio margin.
  A loading weights each market's exposure in its group. A residual shock is the move assumed in
  each market beyond the group's common move. On matched exposure, it reduces the group's credit. A
  floor share is the least share of the requirement on matched exposure that a group keeps.

The limits follow, by subject.

### Spreads, margins and notices

- No spread band is below its asset class's floor.
- A listed market's spread and margin bands change only after seven days' notice. Each spread rate
  stays between its launch rate and twice that rate, and each margin rate stays at or above its
  launch rate.
- The spread charged on reducing or closing a position never exceeds the market's closing spread
  cap. A cap is installed or adopted only at or above what closing a position in the first band pays
  at the widest stress level allowed. That holds under both the current parameters and those the
  market launched with. After listing, a cap can only be lowered.
- The close-out level moves only after seven days' notice, and only within 50% either side of its
  launch value.
- The stress parameters and a listed market's financing markup change only after seven days' notice.
  The operator can hold a stress floor of at most level 1, which lapses after 72 hours. The
  toxicity score's tiers change only after seven days' notice, and stay within 50% either side of
  their launch values.
- The pre-open windows change only after seven days' notice, and each runs for no more than a day.
  There are two windows. One follows a rollback, and the other ends at each opening of a market's
  session.
- A signed benchmark rate moves from the rate already applied by at most 300 basis points for each
  calendar day between their dates. A market that holds positions stays on its benchmark.

### The operator's key pair

A classical release, below, is a release that does not support the operator's ML-DSA-65 key.

- Once the log records the id of the operator's ML-DSA-65 key (FIPS 204), the operator's key is a
  pair. The id is the keccak-256 hash of the key's 1,952-byte public key. Every administrative
  instruction must then carry two signatures:
  - the ECDSA signature of the operator's secp256k1 key over the instruction's EIP-712 digest;
  - an ML-DSA-65 signature over the text `engine.hybrid.v1` followed by that digest.
- The engine checks the ECDSA signature first. It then checks the ML-DSA-65 signature under the key
  whose id the log records, never under a key that the instruction alone names. It rejects these
  instructions as an invalid signature, and the trading server rejects them before the log:
  - an instruction with the ECDSA signature alone;
  - an instruction with another key's ML-DSA-65 signature;
  - an instruction with an ML-DSA-65 signature while the log records no id.
- A secrets bundle needs both signatures in the same way. So does an admission that the log's own
  operator signs for a successor, as at an upgrade while rotation is off.
- An admission by a registry operator's admin key, or by a turn's admin key, needs both signatures
  too. Its ML-DSA-65 half is checked under the key id that the registry records for that admin key.
  The holder reads that id where it reads the address: in the named operator's pair, or in the
  turn's member's candidacy.
- A holder asks a successor for an admission's ML-DSA-65 signature when its configuration names the
  operator's ML-DSA-65 key or an operator registry. The holder's handover challenge, the admissions,
  the secrets bundles and the instructions keep the form that a classical release reads while both
  of these hold:
  - no configuration names either of them;
  - `engine admin` signs from a key file alone.
- A trading server records the id from its configuration's `operator.pq_public_key` in the batch
  that activates V108. V108 does not activate before the id is recorded.
- The instruction that records the id names an address. The engine records the id only beside that
  address, and only while that address is the current operator with no rotation pending. The two
  halves therefore never belong to different keys.
- The trading server first applies any handover that has come due, with a command of its own at the
  same time. That handover may move the key or leave a rotation pending. The server then records the
  id from the state that the handover leaves. It never records the id while the log runs daily
  turns.
- When votes govern the activation, the trading server records the id right before the vote's
  activation applies. It does so only while no daily turns run. A configuration that names no
  ML-DSA-65 key activates no protocol version beyond V107.
- The trading server will not start in three cases:
  - on a log that records another id for the configuration's address;
  - on a log at a protocol version beyond V107, under a configuration that names no ML-DSA-65 key;
  - under a configuration that names one, on a log that runs daily turns and records no id.
- A client request that carries an ML-DSA-65 signature is rejected as an invalid signature. It uses
  no nonce, because no account key has an ML-DSA-65 half.
- A new operator key takes effect seven days after its rotation is logged, and the old key then
  signs nothing.
- Once the log records the operator's ML-DSA-65 key id, a rotation names a pair. The pair is an
  address and a nonzero ML-DSA-65 key id, other than the current pair. A rotation can therefore keep
  the address and replace only the ML-DSA-65 key.
- Before the log records the id, the admin route and `engine admin` keep out of the log a signed
  rotation that names an ML-DSA-65 key id. A classical release would read such a rotation without
  the id.
- A passed vote mirrored from the chain cannot be rejected. A vote that carries such a rotation
  therefore enters the log, and the engine rejects it. A classical release reads that entry
  differently, as it reads any command that a later release adds. At worst, a two-thirds vote of the
  rotation set puts into the log a command that both releases reject. Once the log records the id,
  no handover clears it.
- Under protocol version V108 and later, an election, an installation or a daily turn that names
  another address alone is rejected when it comes due. The event is `election_refused`,
  `installation_refused` or `turn_refused`. When several come due at once, each has its own event,
  in order.
- Under protocol version V111 and later, the registry names every admin key as a pair, which an
  election, an installation or a turn hands over. Only a handover that the log mirrored under
  protocol versions up to V110 therefore names an address alone.
- When such a handover is rejected, the current pair stays, and so do the seated candidate and its
  time in office. A rejected installation still ends the drawn turns and unseats the elected
  candidate, as the registry does on chain. The operator's share then follows the operator's address
  until an election seats a candidate.
- No signed rotation that names an address alone can be pending when such a handover is rejected,
  because the id is not recorded while a rotation is pending.

### Fees, tiers and financing

- At no holding time is the profit fee rate lower than at launch. The base fee moves only between
  its launch value and one and a half times that value. The fee curve moves only to one that is at
  or above the launch curve at every holding time, and that reaches its base rate within 30 minutes
  at most. Each change takes effect after seven days' notice.
- When you add to a position, its opening time becomes a size-weighted average. In that average, the
  part already held counts as no older than the last holding time of the curve that the log launched
  with. This holds whatever curve is current.
- The volume tier table changes only after seven days' notice, and it keeps its launch tiers. A
  tier's day divisor is the least number of UTC days with counted volume over which its threshold
  can be reached. Its best-price share sets where an account's first spread band ends, as a share of
  the market's own first band.
- No volume threshold or day divisor falls below its launch value, and no best-price share rises
  above its launch value.
- At every tier and position size, each market's spread stays between that tier's launch spread and
  twice it. So does the spread of every tier below one whose threshold or day divisor was raised.
- Each tier's margin floor stays at or above its launch value, and a higher tier's floor is never
  above a lower tier's. The initial requirement, which new positions and withdrawals must meet,
  charges every margin band at least the account's tier floor. Close-outs use only the market's own
  bands. A trade or withdrawal admitted below that requirement is in scope, and so is a close-out
  caused by a tier or a floor.
- Each tier's limit on working orders, and its request rate, is set for every tier or for none.
  Where the launch values set them, as the production values do, each stays at or below its launch
  value. Neither falls as the tier rises.
- A new working order beyond the account's tier limit is rejected, while orders already working
  stay. The trading server admits a credited account's signed requests at its tier's rate. A limit
  raised above its launch value, or an order placed beyond a tier's limit, is in scope.
- Each tier's fee discount, financing discount and emissions boost stays at or below its launch
  value, and none falls as the tier rises. No notice or vote can therefore make a higher tier pay
  more fee than a lower one, or raise a benefit above its launch value. A fee or financing charge
  below what the tier's launch discount allows is in scope.
- The daily rollover time moves only after seven days' notice. A new rollover time keeps the
  rollover already due. Each rollover charges one day's financing for each day of sequenced time
  since the previous rollover. Financing charged faster than this is in scope.

### Prices, contracts and calendars

- A listed market's price rules change only after seven days' notice. That holds for tighter rules
  as well as looser ones, and whether or not the market is reduce-only. The rules are never loosened
  beyond the market's launch rules.
- Rules under which a market that holds positions would have no price are rejected, whether the
  market is reduce-only or not, and whether the change is noticed or voted. A change outside a vote
  with no notice is in scope, and so are price rules loosened beyond these limits.
- A futures market's contracts, from the one it prices from onwards, change only after seven days'
  notice. A contract can be added after the last at once to a market that holds no positions and
  whose listing names no sources. A contract renamed, dropped or moved outside a vote with no notice
  is in scope. So is a contract added that way to a market that holds positions or names sources.
- A market with no gap recorded to its next contract rolls onto that contract once its front
  contract has had no price for seven days. It rolls at the first command past the next contract's
  roll time at which the next contract has a price. It rolls from the market's last mark, so the
  move between the last mark and that price is never booked.
- The seven days count sequenced time, including the market's closed hours. They count only while a
  next contract is listed, and start again whenever the next contract changes.
- A front contract that stops being quoted before a gap is measured therefore leaves the market
  without a price for at least seven days. The wait is longer when the next contract is listed after
  the front stops.
- While the front's venues quote it, a roll from the mark takes seven days in which the front has
  had no price, including closed hours. That needs an outage of those venues together with the
  closed hours before, within and after it. A market rolled from its mark sooner is in scope.
- A calendar change by the operator cannot close a listed market within seven days, at any time that
  its current calendar has it open. That holds whatever the market's weekend margin, and whether or
  not it holds positions.
- The limit does not hold back a change that only adds trading hours. Nor does it hold back a change
  that closes the market only from seven days after it is logged. The weekend closure limit below,
  and a pending dividend or split, still apply to such a change.
- A market's first listing may name any calendar. A vote's calendar change waits the vote's seven
  days, and then may close the market at once. A calendar change outside a vote that closes a listed
  market within seven days is in scope.

### Levels, guaranteed stops and knock-outs

- A market's minimum distance for take profit and stop loss levels moves only after seven days'
  notice, and only between its launch value and twice that value.
- A market's guaranteed-stop values move only after seven days' notice, or by a vote. These values
  stay between their launch values and twice those values:
  - the premium;
  - the minimum and maximum distance;
  - the multiples of the minimum distance at stress levels 1 and 2;
  - the premium slope;
  - the gap budget, the price gap that the house assumes when it sizes its worst-case loss on
    guaranteed stops.

  The cap on the market's share of the worst-case loss never rises above its launch value.
- The house caps the shortfall on the guaranteed stops it holds at each market's gap budget, in each
  market and in total. The caps sit below the headroom that stress level 1's utilisation trigger
  leaves. The house rejects a stop, or an added fill, that would pass a cap. A gap past the budget
  costs the house more than the cap.
- A knock-out market is held at listing to its underlying's terms, and its terms never change after
  listing. The terms are these:
  - the underlying's schedule, price rules and quote currency;
  - its financing and contracts;
  - its spread bands and minimum level distance;
  - its guaranteed-stop values.
- A knock-out position is the underlying's position, long for a bull and short for a bear. Its
  guaranteed stop is the trader's level, so the same fill, cap and exit paths apply. Its
  close-spread ceiling is its own, and is adopted beside its underlying's, as the operator runbook
  says.
- The most that a knock-out position can lose, and its premium, are held back from free margin. They
  leave the account's cash only when the level fires, so the exit pays an open position whole.
- A price command for an underlying stores its quotes for its knock-out markets in the same command.
  An account holding both therefore never sees one repriced while the other is stale, and the two
  indexes cannot part. A price command naming a knock-out market is rejected, and no feed names one.
- An underlying's reduce-only switch, stress floors and caps govern its knock-out markets too. The
  knock-out markets take its stress level, count in its house exposure and cap, and share its
  guaranteed-stop cap.
- An underlying's terms move only together with its knock-out markets' terms. They move by a notice
  for the underlying that is recorded for them, and by a relisting that moves them all or none.
- A split or dividend on the underlying is scheduled on its knock-out markets too. One scheduled on
  the underlying alone leaves their positions and levels unscaled.

### Corporate actions and weekend margins

- A dividend or split stays within the corporate limits in the parameters. Those limits move only
  after seven days' notice, and never beyond their launch values. While votes govern, only a vote
  can schedule a dividend or split. At launch, the limits are:
  - the cash dividends that a market pays with less than seven days' notice total at most 10% of
    the share's reference price within any seven days. The units are counted as held at each
    dividend's capture;
  - a split is at most 20 to 1 in either direction, needs seven days' notice, and applies only after
    the capture of every pending dividend;
  - at least two of the market's trading sessions close, on distinct dates, between the action's
    scheduling and its previous close. That previous close falls at least one day after scheduling
    for each trading day beyond the first.

  A dividend scheduled by a vote is not held to the 10% limit, and a split scheduled by a vote does
  not need seven days' notice. The ratio limit, the trading-day rule and the order after pending
  dividends still apply to both. A corporate action already pending when these limits first applied
  to a log keeps the rules it was scheduled under. A corporate action applied outside these limits
  is in scope.
- The production settings give no market a weekend margin, so margins do not change with the time
  of day or week. A weekend margin is a higher margin over a market's weekend closures, which are
  closures of at least 40 hours. One can be added to a listed market, or changed, only after seven
  days' notice.
- For a market with a weekend margin, a calendar change by the operator also cannot narrow or remove
  a weekend closure that starts within seven days.
- A weekend margin applies to new positions and withdrawals from two hours before a weekend closure
  until the market reopens. An account below it when the closure starts is closed out in that market
  at the market's last price. A weekend margin change beyond these limits is in scope, and so is a
  position held across a closure below its weekend margin.

### The house loss trigger and portfolio margin

- The house loss is the house's net asset value less the net capital moved into it. Once the house
  has lost money to its clients over the trailing day, every market rises to the stress level that
  the house loss trigger sets.
- The stress levels keep that trigger at its launch level or above, with a threshold no higher than
  its launch value. A trade or close-out executed below that level while the house is behind on the
  day is in scope, and so is a change beyond this limit.
- While the parameters name offset groups, close-outs use each account's portfolio requirement. That
  requirement is what each position needs alone at the market's margin bands, less each group's
  credit. A group's credit applies to its matched exposure, which its positions on one side offset
  with positions on the other.
- The portfolio requirement is never above the per-position one. It is never below each group's
  floor share of the requirement on that group's matched exposure.
- A close-out closes one step at a time. Each step closes the position or group that restores the
  account with the least value of positions closed. A group's positions close together while all of
  them can trade.
- At the start of a weekend closure, an account is restored once its equity meets the whole
  requirement with the weekend margins. At every other close-out check, the account is restored once
  its equity reaches its close-out level.
- Each step is assessed at the stress level and the volume tier at which its own trades execute. A
  group's later positions are assessed at the house's net asset value and at the volume tier, both
  as the group's earlier trades leave them. The net asset value is valued at the marks.
- Once an instruction's trades are done, the engine checks for close-out every account in which a
  trade, a triggered order, or a take profit or stop loss executed.
- The groups, their markets, loadings and limits are fixed at launch. Each residual shock and floor
  share moves only up, within its limit, after seven days' notice or by a vote. A fast-path vote may
  raise a floor share. The grid's shocks are the same at every time.
- A market given a weekend margin raises only its own bands over its weekend closures, and each
  group keeps its credit. An account below that whole requirement when such a closure starts is
  closed out in the closing markets at their last prices. A market without a weekend margin has no
  weekend close-out.
- New risk and withdrawals are checked against the same requirement at initial bands. Each band is
  at least the account's tier floor. A group is credited nothing while a market in the group in
  which the account holds a position cannot trade.
- Whether an order that only reduces a position raises the requirement is judged with every group's
  credit kept, including the credit of a group whose market cannot trade. Only when it does is the
  account's equity checked against the initial requirement, which credits nothing to such a group. A
  close-all request, a triggered order, a take profit or stop loss, and a close-out are never
  checked against it.
- These are in scope:
  - an account left open below its close-out level after an instruction;
  - a close-out of an account above that level;
  - a fill or withdrawal that leaves equity below the initial requirement that it is held to;
  - a requirement or grid beyond these limits.

### Known limits of the trading rules

- An operator that loses either half of its pair, with no copy, can sign no administrative
  instruction, benchmark snapshot or secrets bundle. The engine rejects `rotate-operator` while
  operator rotation is on. It also rejects it while daily turns name the operator.
- A rotation of the operator's key needs both halves of the current pair.
- Under protocol version V111 and later, the log's key moves on from an operator that has lost a
  half of its pair in one of two ways. The log has no working admin key until one of them happens.
  - The next election or turn to another candidate hands the key to that candidate's pair.
  - While rotation is off, the timelock's installation names a new pair, which signs seven days
    after its mirror is logged.
- Under protocol versions up to V110, elections, installations and turns name an admin key by its
  address alone. None of them therefore moves the key on a log that records the operator's ML-DSA-65
  key id.
- The house loss trigger caps how fast the house loses, not what a fast client takes from the
  house's income. [The loss-rate trigger study](../research/loss-rate-trigger/README.md) gives the
  limit and the kinds of trading it leaves open.
- The profit fee follows each position's own holding time, and nothing links one account to another.
- Opposite positions held in two accounts can each age past the fee curve's last holding time. A
  client may then close one leg as the price moves, and the other moments later. That client pays
  the base fee on a gain that the curve would otherwise have taken.
- Offsetting positions in correlated markets within one account do the same, at some basis risk. The
  toxicity score's spreads and the house loss trigger limit what such trading takes.
- Margins stay the same across a market's closures, and no market carries a weekend margin. The
  house therefore bears any loss beyond an account's equity when a market reopens at a different
  price. The exposure caps limit the house's net position in each market, but not that loss.
- A pair of opposite positions in two accounts leaves the house's net position unchanged, so no cap
  limits it. Across a reopening, one account keeps its gain while the house bears the other's loss
  beyond its equity.
- Every tier trades at a market's own leverage. At that leverage, a client holding such a pair
  across every weekend profits on average on WTI, Japan 225, silver and US Tech 100. That profit
  grows with the margin posted.
- [The launch-caps study](../research/launch-caps/README.md#paired-positions-across-session-gaps)
  measures that profit for each market. A single gap wider than a position's margin and spreads
  makes such a pair profitable at any tier.
- A host that delays or drops a market's quotes lowers that market's markout spread, the unit of the
  toxicity score. That inflates every account's score in the market. The markout floor that each
  listing names limits this, and the floor cannot change once the market is listed.
- Each launch floor is the market's markout spread over a year.
- A position opened and closed at the same reference price within the five-second horizon adds
  nothing to the toxicity score on either trade. One held across a price move counts on both.
  Diluting a score therefore takes trades that bear the price's moves over the horizon.
- A position opened and closed at the same reference price within the five-second horizon also
  counts nothing towards a volume tier.
- Volume counts only once a new position has been held for 60 seconds of sequenced time. A host that
  delays a client's order to open a position delays when its volume counts, and one that holds back
  a closing order holds back that count. Neither grants volume that was not traded.
- A host trading through its own accounts earns a tier only by holding the volume and paying both
  spreads on it, and the profit fee on any gain.
- An option series' mark is derived from its underlying's price, the time, and the volatility
  surface that the operator sets for its expiry. The operator's signature alone moves the surface,
  whether or not votes govern.
- The surface moves only inside the limits that the parameters name, which change only by a notice
  of seven days or a vote. The limits are a level range, a range for skew and curvature, and a
  speed.
- A surface's lifetime is how long it stays usable after the operator sets it. The speed is the most
  that the surface can change across one lifetime, so no run of instructions can move it faster.
- A surface older than its lifetime stops repricing the series. No option series can be traded, so
  these marks value no position. If option positions are ever held, the exit pays them at these
  marks, and the operator's surface is then the oracle.

## Price feeds

Only a venue reached over TLS that ends inside the enclave can set or move a price. Every venue
endpoint is a `wss://` address on the venue's own domain, and its certificate is checked against
root certificates compiled into the binary. The host can therefore delay or drop a venue's quotes,
but it cannot alter them.

A production build rejects a configuration in which too few venues quote a launch market. A market's
`min_sources` is the least number of venues that must quote it within `max_age_ms`, the most that a
quote may age. The build compares the market's `min_sources` with the venues that quote the market,
and with the venues that quote each futures contract that its listing names.

Every production market needs fresh quotes from two venues, except the seven CME-traded futures
markets, the four foreign exchange markets and the twenty US shares. A delay beyond the limits below
on either venue therefore leaves the market without a price.

The seven CME-traded markets are US500, US100, US30, JP225, XAU-USD, XAG-USD and WTI. They take
`min_sources = 1`, and price from Massive's futures feed alone, because Massive's futures data
derives from CME's. EUR-USD, GBP-USD, USD-JPY and AUD-USD take `min_sources = 1`, and price from
Massive's forex feed alone.

These eleven markets have no price while Massive is unavailable. No second source checks a Massive
print, so a bad print within `max_age_ms` sets their price.

The twenty US shares, AAPL to ORCL, take `min_sources = 1`, and price from Alpaca's consolidated
(SIP) feed alone, because Massive's stock feed refuses the launch key. They have no price while
Alpaca is unavailable, and no second source checks an Alpaca print.

Two connections to one venue carry one source name. Examples are Coinbase's Advanced Trade and
Exchange feeds, and Kraken's two connections. The engine holds one quote per source, the one
timestamped later, so a venue read twice still counts once. Either connection keeps the venue's part
of the price while the other fails.

Each market's listing names the sources it takes quotes from. The listing names each source by the
name that the source's quotes carry, with the source's own symbol for the market. For a futures
market, the listing also gives the source's symbol for each contract. A knock-out market takes its
underlying's sources. An option series and a binary take no quotes, so their listings name none.

The engine rejects a quote from any source that the listing does not name. It also rejects a quote
for a contract that the listing does not map to the quote's source. Each quote that the engine
accepts comes from a source that the listing names. The listing gives that source's symbol, so the
log maps the quote to the published history that it can be checked against.

A relisting drops the quotes that the engine holds from any source that the new listing leaves out.
Only a seven-day listing notice or a vote changes a market's sources. No relisting leaves a market
naming no sources once its listing names them.

A connection may quote a market under another symbol than the current listing names for the
connection's source. The trading server then withholds the quotes that the connection sends under
that symbol. The trading server also checks each quote again as it records the quote. That check
reads the listing after any relisting that is due by then.

The trading server holds back the quotes of a connection whose source the listing does not name. A
listing notice or a passed vote that names the connection's source and symbol lets the connection
wait for the relisting without an alert.

A trading server that starts a new log refuses a configuration whose connections contradict its
genesis listings. A production build also refuses a configuration in which no connection quotes a
source that a market's listing names.

The host carries every byte to and from the enclave, including the Roughtime replies that set the
trading server's clock. A host could hold back a venue's stream and delay those replies to move the
clock back to match. The venue's timestamps would then still look fresh. The drift limit on the
clock alone would then let prices run up to `time.max_drift` plus `max_age_ms` behind the market.
The age of a price is therefore measured and limited on the enclave's monotonic clock instead:

- Each venue connection sends a ping every `feeds.venues.ping_interval`. A TLS stream is ordered, so
  the venue's reply to a ping arrives only after every frame the venue sent before it. Any frame
  read after that reply was therefore sent after the ping.
- A quote is processed only within `feeds.venues.max_delay` of the newest ping that had been
  answered when the quote was read. This holds whether the host held the quote back on the network,
  or held back the trading server by stalling its disk or its processor.
- A venue that writes a reply ahead of quotes it has already queued breaks that order. Massive's
  futures feed does so, as the known limits below describe. A connection to it therefore has a stamp
  margin, `stamp_margin`, of 2 seconds. A quote timestamped more than the margin before the newest
  answered ping went out, by the trading server's clock, ends the connection, with every quote
  queued behind it. The trading server then connects again.
- Sequenced time keeps pace with monotonic time whatever the trading server's clock does, falling
  behind by at most 10 milliseconds per second. After a restart, the trading server timestamps
  nothing and drops venue quotes for a time. It waits until sequenced time, advancing at that pace
  from the last timestamp before the restart, has passed the time of every quote carried across the
  restart.
- For a market whose `max_age_ms` is longer than `time.max_drift`, the restart rule holds only as
  far as trusted time admits. A quote therefore counts for at most about its market's `max_age_ms`
  once it reaches the engine.
- A stall after an instruction is timestamped delays that instruction, but not the timestamp of any
  instruction after it.
- A rotation-set member opens its keyless venue connections a minute before its own turn. It holds
  their quotes back until its sequencer runs. When the sequencer runs, each quote kept that way is
  checked at its timestamp against the same `max_delay` and `max_age_ms` as any other, so it gains
  no time.
- A connection that carries a key opens when the turn starts. A vendor allows one live connection
  per account, and the members share it. The markets that such a connection prices therefore have no
  price for a few seconds at each handover.

A quote that sets the price at which an order is executed was therefore sent by its venue at most
about `max_delay` plus `max_age_ms` earlier. Under the production values of 2 seconds and 1 second,
that is 3 seconds, whatever the host clock reads and however the host delays the network. A book
that a venue has stopped updating can be priced for longer, as the limits below describe.

On a connection with a stamp margin, that limit is longer by the margin: 5 seconds on Massive's
futures feed. The margin is judged on the trading server's clock, so a host that moves the clock back
lengthens it by as much.

Known limits:

- Certificate validity is judged by the guest's wall clock, which the trading server keeps on
  trusted time inside the enclave, and revocation is not checked. A host holding a venue's revoked
  private key could therefore pose as that venue. So could a host holding an expired key, before
  the first trusted time sample of a start.
- A locked book is one whose bid equals its ask. It is priced at that price from a feed of
  consolidated quotes, and rejected from any other.
- Alpaca's SIP feed and Massive's stocks feed carry the national best bid and offer (NBBO) across US
  exchanges. In a liquid share, the best bid on one exchange equals the best ask on another many
  times a minute. The mid of a locked book is therefore a real price on those feeds.
- On those feeds, a faulty stream that shows equal sides is priced, not rejected. Only the market's
  divergence check against its other sources limits it. The US shares price from Alpaca's SIP feed
  alone, so nothing limits such a stream on them.
- Every other feed is one venue's book, a blend of providers rather than an NBBO, or both. The blend
  is Massive's forex. These are the single-venue books:
  - Coinbase, Kraken and Bitstamp;
  - CME;
  - Massive's futures.
- On those feeds, equal sides mean a broken stream. A Coinbase or Kraken connection keeps its book
  from earlier messages, and resyncs on such a stream.
- A crossed book, whose bid is above its ask, is rejected on every feed. Which feeds are
  consolidated is fixed by the venue. For Massive and Alpaca, it is also fixed by the path of the
  endpoint that the attested config names.
- A market listed after launch is not held to its `min_sources` by the build. Only the
  `market_unfed`, `market_no_price` and `futures_roll_overdue` alerts watch it.
- A market that takes venue quotes, but whose listing names no sources, takes a quote from any
  source. Only a market listed under an earlier protocol version has such a listing, as the
  [version list](../crates/core/src/protocol/versions.rs) describes, and every launch market names
  its sources.
- A venue sends a book, or a vendor a quote, only when it changes. On a connection to Coinbase,
  Kraken, Bitstamp, Massive or Alpaca, a ping reply may come with no change to a symbol's quote
  since a read before the ping went out. The reply then processes that quote's mid price again,
  which re-dates it.
- The re-dated book is timestamped no later than the venue's clock, or the trading server's, when
  the ping went out. It is held to that ping's deadline. It therefore keeps the same limit, and a
  host that delays the reply only ages it.
- A Massive or Alpaca quote with a side that quotes nothing ends the re-dating of that symbol's
  earlier quote, until a two-sided quote arrives.
- Pings re-date a book for at most 5 seconds after the newest ping that had been answered when the
  book was read. A venue's book stream may stall while its connection still answers pings. The venue
  can then hold its part of the reference price for 5 seconds plus `max_delay` plus `max_age_ms`
  after it sent the stalled book.
- Under the production values, a stalled venue can hold its part of the price for up to 8 seconds
  after it sent the stalled book. That is about 6 seconds when nothing delays the stream.
- While a venue is stalled, the market's price depends on its venues' quotes. The market keeps a
  price only while those quotes lie within `max_divergence_bps` of their median, counted in whole
  basis points.
- BTC-USD, ETH-USD and SOL-USD are each priced by two venues with a 25 bps limit. A stalled venue
  moves their reference price at most about 13 bps from the venue still quoting, which is half the
  limit plus the rounding to whole basis points. Beyond that move, the market has no price.
- Re-dating, and the limit on a quote's age, rest on a venue writing each ping's reply behind every
  quote that it produced before it read the ping. A reply written ahead of quotes waiting in the
  venue's outgoing queue would overtake them, and those older quotes would then look fresh.
- Coinbase, Kraken and Bitstamp were measured to write the reply behind those quotes. On 2026-12-26,
  Coinbase Exchange was measured to do the same on the channel that the trading server reads.
- Massive and Alpaca were measured on 2026-12-26 on their crypto feeds, which the trading server does
  not read. On 2026-12-28 they were measured on the feeds that it does read: Alpaca's stock feed, in
  the pre-market session, and Massive's forex and futures feeds, while those markets were open.
- In each measurement, a test client stopped reading for up to 60 seconds, so that the venue's
  sending backed up behind it, and then sent a ping. On 2026-12-28 the client also sent four pings
  two seconds apart while it was not reading. It then held each stream 9 seconds or more behind for
  two and a half minutes, and sent a ping every half second, as the trading server does.
- Alpaca's stock feed, Massive's futures feed on the contracts that the trading server reads, and
  every crypto feed held their order. Every quote that arrived after a reply was timestamped no more
  than 500 ms before its ping was sent.
- On Alpaca's stock feed, up to 7 MB of quotes queued ahead of a reply, and up to 35 seconds of them.
  On Massive's futures feed for those contracts, up to 1.7 MB queued, which was 60 seconds of quotes.
- On Massive's crypto feed, up to 5.6 MB of quotes queued, and up to 37 seconds of them. On Alpaca's
  crypto feed, up to 350 KB queued, which was 60 seconds of quotes. On Coinbase Exchange's, up to
  185 KB queued, which was 10 seconds of messages.
- Massive's forex feed held its order as far as its timestamps can show. They are whole seconds, and
  they lag by up to 1.2 seconds even when the client reads at once. No quote that arrived after a
  reply was timestamped more than 1.1 seconds before its ping. Up to 3.1 MB of quotes queued ahead of
  a reply, which was 45 seconds of them.
- Massive's futures feed did not hold its order on a connection to every contract that it carries.
  Held 9 seconds behind, that connection left two pings unanswered, and quotes that arrived after the
  next replies were timestamped up to 1.3 seconds before their pings. Held 11 seconds or more behind,
  which is past the trading server's 10-second ping timeout, it left more pings unanswered. Quotes
  after its replies were then timestamped up to 38 seconds before their pings.
- That connection carried about 140 KB of quotes a second. Measured minutes before it, the contracts
  that the trading server reads carried about 16 KB a second, and held their order in every test.
- A Massive futures connection therefore drops a quote timestamped more than its 2-second stamp
  margin before the newest answered ping went out, and ends, under `venue_quote_overtaken`. No
  configuration may set a margin under 1.5 seconds. Honest quotes lag their timestamps by less: up
  to 1.2 seconds on Massive's forex feed, whose timestamps are whole seconds, and up to 0.6 seconds
  on its futures feed.
- Pings still re-date Massive's futures books. On 2026-12-28, the contracts that price US30, JP225,
  XAU-USD, XAG-USD and WTI went more than a second without a quote for 23% to 46% of a three-minute
  window. Without re-dating, those markets would have had no price for that time.
- A reply that overtakes queued quotes by no more than the margin re-dates a book by at most the
  margin. A kept quote may be that much older than the limit says, too. A reply that overtakes them
  by more re-dates the books it finds quiet once. The engine can hold those books for up to
  `max_age_ms`, until the first quote after that reply ends the connection.
- Massive's stock feed has not been measured, because the account used for the measurements has no
  access to it. No production configuration reads it.
- A connection held back for longer may be closed. Alpaca closed one that was held back for 120
  seconds, before it could answer a ping.
- Massive's and Alpaca's documentation says nothing of pings, heartbeats or how often a quote is
  sent. Their connections show they are alive by answering the WebSocket ping that every endpoint
  must answer (RFC 6455). A connection whose ping goes unanswered for `feeds.venues.timeout` is
  dropped.
- Massive's futures and forex feeds price eleven markets with no second source, and Alpaca's stock
  feed prices the twenty US shares with none. No divergence check would catch a reply written ahead
  of queued quotes on those feeds.
- TraderMade's and CME's ping replies have not been measured, and no launch configuration uses
  either. The limit on their quotes' age rests on an order that nobody has checked.
- A production build refuses a TraderMade or CME connection when it loads its configuration, since
  neither venue's ping replies have been measured on any of its feeds. It accepts Massive and
  Alpaca, which were measured on every feed that the production configuration reads.
- The TraderMade, CME and Coinbase Exchange connections re-date nothing. The `coinbase` source's
  quiet books are re-dated by its Advanced Trade connection.
- A re-dated vendor quote is never carried across its market's closure. A quote read before the
  market's hours end is not re-dated into the closure or past it. A dropped connection holds no
  quote, and a connection whose stream is past `max_delay` re-dates nothing.
- A vendor quiet for longer than 5 seconds plus `max_age_ms` leaves its market without a price until
  it sends again.
- The ping limit holds against the host, which cannot make a ping reply overtake what the venue sent
  before it. It does not hold against a venue that lags upstream of its own send queue.
- Coinbase has served one product's book from a source minutes behind its own. It answered pings at
  once and kept the connection's other products current meanwhile.
- Prices stay safe in that case because each quote carries the venue's own time. The engine counts
  no quote older than `max_age_ms`. Re-dating moves a book's timestamp on only by the time since the
  book was read, so the market loses that venue rather than taking its old price.
- A book sent after a re-dated one takes the re-dated book's timestamp only when its own timestamp
  is still within `max_age_ms`.
- A product may send books that are already older than `max_age_ms` when they arrive, measured from
  when the venue sent them. After 2 seconds of such books, the server raises `venue_stale` and
  resubscribes the product.
- The product is resubscribed alone on its connection where the venue allows that, and on a new
  connection if it stays stale. The server resubscribes again after each further 2 seconds of such
  books, with backoff.
- Every part of this limit rests on the rate of the monotonic clock, as
  [the enclave's clock](#the-enclaves-clock) describes.
- A futures market's chart history from before its log begins is seeded from a provider's bars. At
  each later roll, the bars are shifted by the price gap between the old and the new contract.
- The seeded bars take each roll's gap from the provider's minute closes. For a roll that the log
  records, the trading server measured that gap on its own quotes instead. Once the log has recorded
  a roll, seeded history can therefore sit above or below the log's prices by the difference between
  the two measurements.
- Seeded history is marked `seeded_from_provider`. A mark from the log replaces it, and nothing the
  engine trades on reads it.

## The published log

The trading server sequences instructions, which means that it orders them, timestamps them and
applies them to the engine. It publishes every instruction, together with the events that the
instruction produced. At regular intervals, called checkpoints, the enclave signs the state root and
posts it to the vault. The state root is a fingerprint of the entire state. It is the top hash of a
tree whose leaves each hold one part of the state, such as an account or a market.

Anyone can replay the log with this repository's code, and check the signed root at each checkpoint.

A receipt-backed deposit is one that the engine records from the vault's deposit receipt. A root
signed before its log activates protocol V91 leaves out part of each receipt-backed pending or held
deposit's record. It leaves out the reference that the record names inside it, and a held deposit's
screened payer and the reason it is held. The signature over a daily snapshot's whole encoding binds
them, as described below.

Replies, stream entries and signed withdrawals leave the trading server only once the batch that
holds them is durable on disk.

### The command prefix and prefix points

A checkpoint also signs what the log's commands add up to. The trading server hashes each command,
from its canonical JSON, into a cumulative command prefix. Each checkpoint signs the prefix after
its last command, so a later dispute can name commands against a checkpoint.

A command whose seal is in the `engine.command-origin.seal.v2` format hashes in chunks. Its digest
starts as the digest of the first 65,536 bytes under the domain `engine.log.command.v2`. Each
further 65,536-byte chunk is then hashed onto the digest before it with SHA-256. A contract can
therefore rehash a command larger than a transaction one chunk at a time, with the SHA-256
precompile. Commands with an earlier seal keep the one-shot digest under `engine.log.command.v1`.

A checkpoint also signs a root over prefix points. A prefix point is a sequence number with the
cumulative command prefix after that command. The checkpoint's last command is a point. A new point
is also taken after every 1,000 commands or 1 MiB of entries since the last point, whichever comes
first, and every checkpoint entry is a point.

A checkpoint's points start at its parent's and end at its own. A dispute can therefore name a
stretch of the log between two signed prefixes without the commands before it.

### Bounded state

In protocol version `V114` and later, every entry of the state, a leaf, is bounded. A dispute's step
therefore carries a bounded amount of state. Versions up to `V113` keep the state that they wrote
within their own rules. The [version list](../crates/core/src/protocol/versions.rs) describes each
version.

Each collection and string that a listing, the parameters, a vote or an instruction carries has a
cap. The cap is about four times the largest launch value, with room where launch uses none. The
engine rejects an instruction past a cap, with a reason that names the cap and repeats none of what
the instruction carried:

- a listing, a notice or a vote is rejected as the administrative instruction that it is;
- a price is rejected whole, and none of its quotes is stored;
- any other instruction is rejected as `input_refused`.

Some state has a limit of its own:

- The binary parameters name only listed markets. Binary state is kept for at most 16 underlyings
  at once.
- An underlying's volatility level, weekly step and listing horizon are removed once neither the
  parameters nor a listed series names the underlying.
- At most 64 short-notice dividends go ex from seven days ago on.
- The benchmark history keeps at most 16,384 dated observations.
- A restriction or relisting that would merge a market's margin bands past 16 bands is rejected.
- A quote past its freshness window gives its source's place up to a new source.

The trading server refuses to process an instruction whose canonical JSON takes more than 16 MiB.
The tools that build instructions refuse such an instruction first. In `V114` and later, a replay
rejects a log entry that holds one.

Some records and parts of the state have leaves of their own. The remaining-state leaf and an
account's reversed-deposit leaf therefore stay bounded however many records the mirrors and
listings add. A dispute step also reads the largest parts only when it needs them. These have
their own leaves:

- the waiting elections, the rotation sets, the turn assignments and the rejected turns;
- each penalised member's fault record, and each account's time in office;
- the frozen binary models and launch terms;
- each market's launch bands and proposed listing;
- each pending governance change;
- each of an account's reversed deposits;
- the binary option terms and the offset grid of the protocol parameters;
- the pending parameter notice, and the offset grid that the parameters launched with;
- the listing that a waiting close-spread ceiling adoption binds;
- the restrictions that apply, and the market baselines stored while a restriction applies;
- each underlying's option volatility surfaces, binary settlement windows and binary volatility
  level;
- each benchmark's dated rates;
- each market's pending listing notice.

In protocol versions up to `V122`, the parts from the binary option terms to the dated rates are
kept in the remaining-state leaf. In protocol versions up to `V126`, each market's pending listing
notice is kept in the leaf of its launch bands and proposed listing.

The engine's bounds test walks the shape of every leaf's state and every instruction. It fails on a
collection or string with no stated limit. It prints the worst-case size of the remaining-state
leaf, of one market's leaves and of each part that has a leaf of its own.

Each holder that a corporate action captures has a leaf of its own. The action's leaf keeps the
instruction, the number of holders captured and the reason that a failed split failed.

A dispute step reads the remaining-state leaf, the leaves of the markets it reads and the bounds
leaves of the markets whose bounds it reads. A market's bounds leaf holds its launch bands and
proposed listing. Every step also reads the records that every witness gives whole. These are the
operators' records, from the waiting elections to the time in office, the frozen binary models and
launch terms, each pending governance change and the exit terms.

With every cap reached at once, the remaining-state leaf takes at most about 241 KB. One market's
leaves take at most about 412 KB besides its trail peaks, which have a leaf of their own. Its
bounds leaf takes at most about 345 KB. A step that reads all 256 markets other than binary strikes
and all their bounds reads about 194 MB of these leaves. The markets of up to 2,000 binary strikes
and the records that every witness gives whole come on top of that.

A step that reads a part with a leaf of its own also reads that part's leaf. The largest such leaf
is one underlying's option surfaces, at most about 2.2 MB. A pending listing notice's leaf takes at
most about 322 KB. None of these sizes has yet been measured against the dispute's step budget.

While the activation of `V123` moves the parts into their leaves, the remaining-state leaf still
holds each part not yet moved, up to about 8 MB. The activation of `V127` moves the notices into
their leaves, one market in each dispute step. Until a market's notice moves, the market's bounds
leaf holds it.

### Checks against the vault

With `[checkpoints]` configured, the trading server verifies its replayed log at startup against the
latest commitment posted to the vault, at custody finality. It rejects a shorter or conflicting log
before it serves anything or opens its history for writing. Checkpoint signatures are verified
against their chain, their vault and their named signing key.

Each new checkpoint also signs the exact sequence number and root of its predecessor, which the
vault compares atomically. Two publishers with one key therefore cannot both extend the vault's
chain.

The vault counts each signing key that it installs as a new signer epoch. The trading server posts
each checkpoint to the vault's checkpoint store. The store keeps every field that the enclave signs
for each sequence number, with the signing key and the block time of the post. The store rejects a
checkpoint in four cases:

- its epoch is not the vault's current signer epoch;
- it covers more instructions than the store's interval cap, counted from its parent or, with no
  parent, from the log's first instruction. The cap is 1,048,576 (16 to the fifth power) at launch.
  It is set when the vault is deployed, and limited to between one and that many;
- its timestamp is earlier than its parent's;
- its timestamp lies more than the store's tolerance from the block's time, either way. The
  tolerance is 15 minutes at launch. It is set when the vault is deployed, and limited to between a
  minute and 30 days. A checkpoint that covers exactly the interval cap may carry a timestamp older
  than the tolerance, but no later one.

The cap keeps the instructions between two checkpoints to five rounds of a replay dispute's 16-way
split, as [The replay dispute game](#the-replay-dispute-game) describes. The trading server writes a
checkpoint after every interval cap's worth of instructions, whether it can post it or not.

After a posting delay, it posts the checkpoints it wrote as a chain, oldest first. Each full link is
exempt from the tolerance, and the newest link meets it. While a signed checkpoint is not yet final,
the trading server also writes links counted from the last final checkpoint. If that signed
checkpoint goes stale before it posts, the chain from the last final checkpoint posts instead,
except in the cases listed under the replay dispute game's known limits.

### Seals

The enclave seals each instruction. A seal signs a chained digest of the instruction, its timestamp
and its events. The digest is chained to the digest before it, back to the last checkpoint, whose
sequence number and root start the chain. A seal in the `engine.command-origin.seal.v2` format also
signs the instruction's sequence number and the vault's signer epoch, so a seal names the epoch it
was made under.

`engine replay` computes every instruction's chained digest, and checks that every seal is well
formed. A well-formed seal has these properties:

- a 65-byte signature with an Ethereum recovery id;
- both scalars in range, and a low `s`;
- a signing key that is not zero;
- the log's deployment, once the replay knows it;
- logged events.

`engine replay` checks a seal's signature in full only at the first and last instruction of each
run. A run is the longest stretch of consecutive instructions in one checkpoint interval whose seals
name the same signing key, deployment and epoch, in the same format. A run ends at any of these:

- a checkpoint;
- a seal that names another signing key, deployment or epoch, or is of the other format;
- an instruction with no seal;
- the end of the log.

A run therefore never spans a change of the signing key that its seals name. The run's last seal
signs a digest that chains every instruction, timestamp and event set since the checkpoint. When it
verifies, its signing key chained exactly those instructions in that order, barring a keccak-256
collision.

An instruction altered, inserted, dropped or reordered after it was sealed therefore fails the
replay. It fails at a seal of its run, or of the next run in the interval, and the error names that
seal and its run. A run whose seals were relabelled to name the signing key of the run after it, so
that the two merge, fails at its first seal. A run relabelled to name the signing key of the run
before it fails at its last seal.

The replay checks the open run before it reports any later fault, so the run's failure comes in log
order. It applies a run's instructions before the seal that authenticates them is checked. That
order changes only where a fault is reported, because a replay takes no action on the state that it
computes. `engine replay --every-seal` checks every seal in full, as described below, and with
`--snapshots` it does so in each range.

### Replay in ranges

`engine replay --snapshots <dir>` replays a log in ranges, several at once, from the daily snapshots
in `<dir>`. A trading server with `[daily_snapshots]` keeps the engine's state at the first
checkpoint of each UTC day, and serves it beside the archive.

Beside the state, each snapshot carries the replay state. That is what a replay of the log holds
after that checkpoint, built up from every entry before it. It is made of these parts:

- the instruction count;
- the running digest of every instruction, and the latest instructions' digests;
- the number of checkpoints, and the checkpoint accounting, which reconciles cash, unpaid
  approvals, distributions and pending or held deposits with the vault's records at each checkpoint;
- how far the genesis instructions have applied;
- the protocol activations, and the sequence number of the latest parameters;
- every checkpoint's signing key and root;
- the daily turns taken, with the instruction that took each;
- the withdrawal approvals in payout order, with their latest authorizations, and the approvals that
  a checkpoint deferred;
- each signing key's last `pq` seal through the checkpoint. The encoding leaves this part out while
  no signing key has sealed, so a state from before the seals encodes as it did.

A snapshot also carries the dashboard record at the checkpoint, and the chain anchors of the trading
server's chart history there.

The trading server's enclave signs each snapshot with both halves of its hybrid identity, ECDSA and
ML-DSA-65. The signature covers these values:

- the deployment;
- the offset of the snapshot's checkpoint in the log, and that checkpoint's root;
- the SHA-256 of the state's encoding, of the replay state and of the anchors, each as written;
- the PQ key id of the enclave's ML-DSA-65 key.

The snapshot carries the enclave's ML-DSA-65 public key. A start requires both the ECDSA and the
ML-DSA-65 signatures to verify, as described below. A replay in ranges does not rest on the
signature. With `--custody-config`, the replay checks the signature against the vault's signer
epochs, as [post-quantum cryptography](#post-quantum-cryptography) describes.

Snapshots of the earlier formats still split the log, but no start takes one. Format 3 is signed
with ECDSA alone, over the same parts except the key id. Format 2 is signed with ECDSA alone over
the state, and carries no replay state. Format 1 is unsigned.

The replay splits the log at each snapshot's checkpoint. It starts a range from a snapshot only
where two things hold. The log must hold a checkpoint at the snapshot's offset equal to the
snapshot's, which the replay checks as it checks every checkpoint. The root that the replay computes
over the snapshot's state must be that checkpoint's root. The replay computes it with each market's
index of working orders rebuilt from the accounts' orders.

A snapshot of a state written under protocol versions up to V26, or from before custody finality,
is rejected. A snapshot of a
checkpoint that the log does not hold starts no range, and the replay names it. An example is a
snapshot that a trading server wrote in a tail that it later set aside.

When the directory holds snapshots that carry the replay state, only those split the log. Each range
from such a snapshot goes on from its state and its replay state, as a whole replay would hold them
there. It runs through the checkpoint where the next range starts. Each range checks its seals as a
whole replay does, holding them to the ML-DSA keys that `--pq-key` and the attestations name. It
rejects a snapshot whose replay state carries another ML-DSA key for such a signing address.

The replay accepts the ranges only where each range starts from what the range before it ended with:

- the checkpoint at which the range before ended;
- the state that range ended in, compared by the SHA-256 of the whole state's encoding, which also
  binds the parts of the state that the root leaves out;
- the replay state that range built, compared by the SHA-256 of its encoding.

A snapshot whose replay state is not the log's therefore fails the replay, naming the snapshot. A
replay in ranges applies the log as one history from genesis, as a whole replay does, barring a
SHA-256 collision. It reports the fault of the earliest range that holds one.

A directory of older snapshots, which carry no replay state, still splits the log. There, what a
whole replay carries across a checkpoint besides the state is handled in two ways:

- Some of it is reset at every checkpoint, such as the seal chain.
- Some is recomputed from the ranges' own results in log order. Examples are the checkpoints that
  typed withdrawal authorizations name, and the approvals deferred before a range.

Such a replay does not compute the running digest of every instruction, or the checkpoint
accounting. Without that digest, a `pq` seal covers only its checkpoint interval. Each range
therefore checks in full each signing key's last `pq` seal of every interval.

A snapshot crafted so that building its indexes or its root overflows the engine's arithmetic stops
the replay with a panic rather than an error. It never passes.

### Daily snapshots in the bucket

With `[archive]`, a trading server uploads each daily snapshot to the bucket as soon as it publishes
it. It removes its host's copy of a snapshot only when both of these hold:

- a read of the object from the bucket's public URL, over TLS that ends in the enclave, gives back
  the length and SHA-256 that its manifest line names;
- the snapshot is timestamped more than `daily_snapshots.local_window` before the newest.

Of the snapshots timestamped more than `daily_snapshots.local_window` before the newest, it always
keeps the newest, whether or not the bucket has confirmed it. Its manifest keeps every line. It
answers a request for a snapshot that its host no longer holds with a 308 to the object.

`engine replay --snapshots <URL>` takes a trading server's public origin as its URL. It downloads
every snapshot that the manifest lists at or before the log's last checkpoint. It downloads each
from the server, or from the object that a 308 names, and takes each only as the bytes that its line
names. It then replays from them as from snapshots on disk.

A rotation member's start follows a 308 only to the bucket that its own `[archive]` names, where it
names one. Otherwise it follows a 308 to any object of the snapshot's file, which it checks as any
other.

The snapshot files and the manifest are the host's. A host can remove or alter a snapshot before its
upload, as it can remove one at any time. The upload sends only the bytes that the file's line
names, so an altered file creates no object.

A manifest line whose file name is not the one that its offset gives maps to no object key in the
bucket. An object key is the name of an object in the bucket, not a cryptographic key. However many
lines share that name, none is uploaded, read or removed. The trading server raises
`daily_snapshot_unreadable` for that name. Wherever a reader takes a snapshot from, it checks it as
above. It fetches, writes or redirects to a snapshot only under the name that its offset gives.

### Starting from a daily snapshot

A trading server starts from its newest usable daily snapshot, and from the log's segments on its
host after the snapshot's checkpoint. It takes no snapshot newer than the newest one whose frozen
copy of the chart history it holds. It reads none of the log before the snapshot.

These also read none of the log before the snapshot:

- a rotation member's replica;
- a standby's copy;
- a handover successor's copy;
- the re-derivation of the financing rows of a rollover after the checkpoint.

Two reads still need older segments:

- A posted log head older than the last 65,536 instructions before the snapshot's checkpoint is
  checked by hashing the log's instructions from the head onto the checkpoint. The snapshot carries
  the links of those last 65,536 instructions.
- A rebuild of the account history index re-derives its rows from the newest daily snapshot before
  each command that it takes.

The log's local window keeps every segment from the earlier of two checkpoints on. One is the newest
snapshot's checkpoint. The other is the checkpoint of the newest snapshot that is older than the
history index's retention period and whose file matches the hash in its listing.

A new history index on a log whose oldest segments left the host starts after the second of those
snapshots. It first puts back from the archive's bucket the segments after that snapshot that the
host lacks. It does the same after the retention period grows.

A start may read the log from a posted head after which the window removed segments, as after head
posting stalled for longer than the window. Such a start first puts back every segment that the
window removed. So does every whole replay of a copy, newest first, so the host's segments stay one
run. With `[snapshots]`, whose history index rebuilds and repairs from the log's start, the window
does not run.

A usable snapshot meets all of these conditions:

- It is of the current format, which carries the replay state and the hybrid signature.
- The log holds its checkpoint, signed by the address that the vault names at its sequence number,
  and that signature verifies. Where the vault accepted a checkpoint at that sequence number, that
  address is the checkpoint's signing key. Where it accepted none, the address is the signing key of
  the checkpoint that the vault finalized, on which the snapshot rests. Under mock custody, it is
  the trading server's own key.
- The snapshot's own signature is by the pair that the vault records for that checkpoint. The ECDSA
  signature must recover that address. The ML-DSA signature must verify under the key that the
  snapshot carries. That key's id must be the PQ key id of the signer epoch under which the vault
  took the checkpoint.
- Its checkpoint is at or before the checkpoint that the vault finalized. Where the vault accepted a
  root at that sequence number, the checkpoint has that root.
- Its checkpoint is the one that the log on the host holds at the snapshot's offset.

None of these therefore vouches for a snapshot:

- a key that the vault has since retired;
- an address that the timelock installed again under another ML-DSA key, for a checkpoint of its
  later signer epoch;
- the key of a signer epoch for which the vault records no ML-DSA key.

A snapshot whose ML-DSA signature is stripped or altered is passed over, never read as classical.

The signature is checked before the state or the replay state is decoded. The start then computes
the root over the snapshot's state, which must be its checkpoint's root. It checks that the replay
state stands for that state and checkpoint. It then replays the log after the checkpoint as a whole
replay does, checking these:

- each instruction's seal, from the checkpoint's link on;
- each later checkpoint's signature and root;
- each later withdrawal authorization, whose checkpoint may be one that the snapshot carries. For a
  recovery pinned to the vault's signing-key history, a checkpoint before the snapshot that such an
  authorization names is taken from the vault.

The start takes on trust the state and the replay state at the snapshot's checkpoint. It takes them
on the word of the pair that signed that checkpoint. The log after the checkpoint is checked as
described above. A posted log head at or below the checkpoint is bound to the running digest that
the snapshot carries.

A snapshot whose signature, root or checkpoint does not pass is passed over for the next newest,
three at most. A snapshot whose state's root or replay state then does not check gives way to a
whole replay. So does the start when no snapshot passes. Each rejection raises the Warning
`snapshot_start_refused`.

### The dashboard and chart history after a start

The start's dashboard record continues from the one that the snapshot carries. Its chart history
continues from a frozen copy of the cache, which the marks task wrote at the snapshot's checkpoint.
The start takes that copy only when every chain matches the anchors that the snapshot carries, and
the copy's rows are the ones whose root the snapshot carries.

That root is a Merkle-Patricia trie root over every row, keyed by its market, resolution and bucket.
The marks task computes it from the copy after checking each row's tag under the key that wrote it.
The start computes the root again from the rows as it imports them, in one transaction. The
transaction commits only when the root matches.

A row that the host changed, added, removed or moved therefore leaves nothing imported. That holds
whether the host changed it before the start, or while SQLite reads the file. The check needs no
key, so a start under new keys on the same host keeps the chart history.

A snapshot written before it carried the root is taken only when every row authenticates under the
cache's key. A copy that does not pass is set aside with Warning `marks_cache_rebuilt`. The chart
history before the snapshot is then lost, until a provider backfill restores what it can. The marks
task writes the copy after the marks of every instruction through the checkpoint, and before any
later instruction's marks.

With `[snapshots]`, a start with no recovery cache that verifies replays the whole log. It does so
because it rebuilds the account history index from the whole log, which must index only what the
start verified. With `[daily_snapshots]` too, a start takes only a recovery cache that carries the
replay state, so the daily snapshots go on after it.

### The segments before a snapshot

The segments before the snapshot's checkpoint are what the host says they are, except for those that
the trading server checks. A replay from the snapshot reads none of them. Without `[snapshots]`, no
signed catalog vouches for them.

Once it has started, the trading server checks, on a thread of its own, the instructions before the
checkpoint whose links the snapshot carries. Those are the last 65,536 instructions. It checks those
that the log on the host holds, from the first after the activation of the protocol version that
keeps every withdrawal approval in the engine. The checks are these:

- Each instruction must extend the link before it as the snapshot says, which binds its bytes,
  events and seal.
- Each checkpoint among them must follow its own instruction, with the root that the snapshot
  carries for it. No checkpoint that the snapshot carries may be missing.
- Each withdrawal entry must follow its approval and the checkpoint that its authorization names,
  with that checkpoint's root, where both are among the instructions checked.
- Each checkpoint and withdrawal entry must be signed by a recorded signing key.

A whole replay checks no more of where a withdrawal authorization sits. Neither checks that every
authorization is present.

Nothing that the trading server vouches for is read from before the first instruction it checked.
Until the check ends, that first instruction is the one after the snapshot's checkpoint. A stream's
backfill from earlier is rejected with 400, naming the public archive, as one from before the log's
first segment on the host is. A financing charge's rows are checked against their file only from
there on.

A rotation member or a standby whose copy trails that instruction is rejected too. It then fetches
the completed segments past its copy's head from the public archive and its mirrors. It takes each
entry after the head only once its seal and link continue the copy, as a streamed entry's must. A
member's replica applies such an entry first. The member or the standby then follows the stream
again from the new head. A segment of 10,000 instructions brings that head within the checked range.

The archive, whose answers are not signed, serves the segments as the host holds them, which anyone
checks by a replay. A rotation member's or a standby's copy fetched from an archive mirror may hold
altered segments before its snapshot. It never serves them, and a whole replay of the copy rejects
them, as when no snapshot passes.

### What each replay trusts

A whole replay trusts, for checkpoints and withdrawal authorizations, the signing key that it pins,
the attested signing keys, or the vault's signing-key history. It computes everything else from the
log.

A replay in ranges trusts the same, and nothing that a snapshot says. A snapshot changes only where
a range starts, and its replay state must be the one that the range before it built. With
`--custody-config`, no range starts after the vault's finalized checkpoint.

### The cost of a replay in ranges

A replay in ranges is projected, not yet measured, to take about 25 minutes for 30 days of launch
flow at 100,000 accounts. Launch flow is the expected mix of prices and orders, and 30 days of it is
about 246 million instructions. The projection assumes a machine with 20 physical cores and 64 GB of
memory, with `--signer` and `--pq-key`, or `--attestation`.

The projection takes about 79 CPU-microseconds an instruction with run-end seal checks. It takes
about 40 CPU-seconds to load each day's snapshot and compute its state root. That is about 20,800
CPU-seconds in all. The projection assumes that each range keeps about 1.6 cores busy, as one
replaying alone does.

By default the replay runs one range for every two physical cores, which is ten ranges here. When a
range finishes, it takes the next day. A range replays no faster than one core applies its
instructions. More cores therefore shorten the replay only while there are days to share among them,
and ranges that slow each other lengthen it.

At 10,000 accounts, an hour of flow replayed whole in 78 seconds. It replayed in eight ranges on
seven jobs in 32 seconds, on a shared machine.

Each range holds an engine of its own. Seven ranges at 10,000 accounts peaked at 0.9 GB together, so
a range at 100,000 accounts holds about 1.3 GB. Memory therefore limits `--jobs` as cores do.

With `--custody-config`, the replay first scans the log for the checkpoints to ask the vault about.
It reads the log's segments one per core at a time, and parses only the entries that are not
instructions. At 10,000 accounts the scan took 0.2 seconds, where a whole read took 18 seconds. At
100,000 accounts it reads about 390 GB from disk. At a read rate of 2 GB a second, that takes about
three minutes.

### Replays that check every seal

These replays check every seal in full:

- a trading server's recovery;
- the log-head prefix pass;
- the startup history rebuild;
- a member's replica build;
- the replay of a log copy that one trading server takes from another.

Each goes on to sign over, or hold as its own, the running digest of every instruction that log
heads carry, as described below. That digest reads each seal's bytes.

A replay that checks every seal checks them on a pool of threads. It uses one thread per core,
unless `node.replay_workers` or `engine replay --replay-workers` sets another number. A second
reader of the log's files finds each sealed instruction ahead of the replay. The threads check its
seal while the replay applies the instructions before it.

The replay applies an instruction only once its own seal has been checked, and in log order. It uses
a thread's verdict only for the seal and the chained digest that it computed itself, from the
instruction that it applies. It checks any other seal itself. Once the second reader passes an
instruction that the replay never reaches, the replay checks every later seal itself.

A host that serves different bytes to the two readers therefore changes only which thread checks a
seal. A seal that fails stops the replay at its instruction with the same error. A log that cannot
be read a second time, such as a pipe, is checked entirely by the replay's own thread.

### Threads of a whole replay

A replay of a whole log reads the log on a thread of its own. That reading thread checks and parses
the log. The replay applies each instruction on another thread, in log order. A fault in the log
therefore stops the replay at the same entry, with the same error, as a read on one thread would.
`engine replay`, a recovery and the replay of such a copy each read a whole log this way.

The replay computes its state roots on a third thread, once the engine holds its state tree. At each
checkpoint, the replay reads that root's leaf writes from its own state and hands them to that
thread. It then applies the next instructions while the thread hashes them.

The replay compares each root with its checkpoint's root before the next checkpoint. It also
compares it before it reports an error of its own or of its reading thread, and before it finishes.
A root that differs therefore fails the replay at its checkpoint, with the same error, ahead of any
later fault.

By then the replay may have applied up to one checkpoint's instructions past that checkpoint. A
recovery may have seeded its marks cache and dashboard record from them. The recovery serves
nothing, and its next start seeds both afresh. A member's replica answers for each checkpoint it
verified as it passes it, so it compares each root at its checkpoint.

### Log heads

With `[log_heads]` configured, the enclave also signs log heads. A log head states the sequence
number of the newest instruction that the trading server has released, and a running digest of
every instruction up to it. Checkpoints do not reset the digest, so a posted head commits to the
whole history.

A dedicated relayer posts each head to the `LogHeads` contract. The contract checks the head's
signing key against the vault's `checkpointSigner` and `signerEpoch`. It keeps the highest sequence
number for each signer epoch. A signer epoch is the period during which one signing key is installed
in the vault.

Each post names the previously accepted head that it extends. A longer divergent copy therefore
cannot replace the anchor without containing it.

Each head carries an ML-DSA-65 signature beside its ECDSA one. The contract checks it on chain only
where a head does more than move the heartbeat clock. The trading server and the members check it
off chain, as [post-quantum cryptography](#post-quantum-cryptography) describes.

### Copies of the log

The digest reads each instruction's seal as the 65 bytes that its signature holds, however a copy
writes them. A copy of the log therefore holds its writer's digest.

A trading server takes a copy of another trading server's log in three cases:

- a successor restores it from an archive or a predecessor;
- a rotation member follows the operator;
- a standby takes over.

The trading server rejects the copy if an instruction that a checkpoint covers carries no seal, or
carries a seal by a key that the vault never recorded.

An instruction of that kind after the copy's last checkpoint is rejected by a handover's and a
takeover's replay. A member's replica instead keeps those instructions in
`<log_dir>.unaccepted-<seq>`, raises the Critical alert `copy_tail_unaccepted`, and cuts the copy
back to its last checkpoint. The operator's stream then refills the copy.

### A member's start from a snapshot

A rotation member whose copy is empty backfills it from the archives of the operator it follows.
With `[daily_snapshots]`, it starts its replica from the newest snapshot that meets three
conditions:

- It is one that the member holds or that the archives list.
- The copy holds its checkpoint, and the vault has finalized that checkpoint.
- Its state is from before the member in office began its current run of consecutive turns, as the
  finalized schedule draws them at trusted time.

A member that has held the log before takes no snapshot after the last instruction that its account
history index took. Its replica therefore passes where its index and its chart history stopped.

The member fetches a listed snapshot whole, checking its length and hash against its listing. It
takes a snapshot only when its signature covers the state's bytes, and is by the key that signed its
checkpoint, a key that the vault recorded. It checks the signature before it decodes the state. The
copy must also hold that checkpoint at the snapshot's offset.

The member tries the three newest snapshots in turn. It removes a fetched snapshot that it rejects,
and fetches an archive's copy of a held snapshot that it rejects. A copy that credited a deposit or
approved a withdrawal before custody finality is replayed whole, as for a recovery cache.

Before the snapshot's checkpoint, the member applies nothing. It checks every instruction's chained
digest and seal, every checkpoint's signature and sequence number, and every withdrawal
authorization, as a whole replay of the copy does. From the instructions, and the events that their
seals cover, it computes what that replay carries across the checkpoint besides the state:

- the running digest of every instruction;
- the checkpoint accounting;
- the approvals still to pay, in payout order, with their latest authorizations;
- who sequenced each range.

The member's replica then applies the snapshot's checkpoint. It computes the root of the snapshot's
state over every key, with each market's index of working orders rebuilt from the accounts' orders.
That root must be the checkpoint's. The replica then replays the copy from there.

A thread of its own then applies the copy before the snapshot to an engine of its own, checking each
instruction's events. It keeps the financing rows of the rollovers there for the member's history
index, which a whole replay would have kept as it went. If the member's turn starts before that
thread finishes, the thread stops. The history index then derives the remaining financing rows by
replaying the log.

The marks history that the member builds starts at the snapshot. For the markets that the provider
backfill does not cover, it serves log-derived marks from there until a whole replay at its next
start.

A member that follows fetches that backfill only for the stretches that its marks cache lacks. It
works out those stretches from the oldest and newest bars that the cache file holds. It reads the
file without the cache's key, so it verifies none of the file's rows. A host that alters the file
can therefore make the member fetch more or less than it lacks.

Suppose that the member leaves one market's stretch unfetched. Suppose also that the cache file,
when the member imports it at its start, already records that market's backfill as complete. The
trading server then serves no provider history for that stretch until its next full replay. This
costs only the history shown on a chart, and nothing that the public log proves is affected.

A failure of the snapshot or of the copy raises the Warning alert `snapshot_start_refused`. The
replica then replays the whole copy instead, which rejects a faulty copy for itself.

The member trusts the state at the snapshot's checkpoint. It trusts it on the word of the
vault-recorded key that signed that checkpoint and the snapshot, as the vault and every exit trust
that checkpoint's root. A fault of that enclave carries into the replica as it carries into the
vault, and a whole `engine replay` finds it. A member whose copy holds instructions rebuilds its
replica by a whole replay, as every later start does.

### A restart against the posted head

Before a restarted trading server writes anything, it reads the posted head through the custody
quorum. It will not start on a log that lacks that head. It then raises the Critical alert
`log_rollback`, naming the missing range or the sequence number whose digest differs.

It first checks the head's ML-DSA signature, read from the log that the head's post emitted. A head
whose signature fails does not stop the start. The trading server raises the Critical alert
`log_head_pq_invalid`. It then checks its log against the signer epoch's newest head whose ML-DSA
signature `LogHeads` verified instead.

A start from a snapshot at or past the posted head hashes the instructions after the head, through
the snapshot's checkpoint, onto the head's digest. It requires the digest that the snapshot
certifies. A match proves that the snapshot's history holds the head, and none of the log before the
head is read.

A posted head may overtake the running trading server, at a higher sequence number, or with another
digest at a sequence number that the server retains. Such a head freezes sequencing once its ML-DSA
signature verifies. A head whose signature fails freezes nothing, and raises `log_head_pq_invalid`.

### Known limits of the published log

- **A stall passes through the rotation set.** A stall is deterministic, so every member stops at
  the same instruction. With rotation on, the stopped member's log heads stop advancing, and the
  liveness rule promotes the next member. That member stops at the same instruction. The rule
  therefore promotes every member in turn, and each logs one more rejected instruction. Only a
  release that raises the horizon ends the stall.
- `engine replay` checks the seals between a run's first and last only for their form, since the
  chained digest leaves seals out. A log whose signatures there were altered, with their signing key
  and deployment kept, replays to the same state, events and roots. Its running digest, which reads
  each seal's bytes, differs from its writer's, and from any posted log head that covers it.
- The same is true of a log in which the seals of a block of instructions were relabelled to name a
  signing key. The block lies between two runs of that signing key, and that signing key's last seal
  chains it. `engine replay --every-seal` rejects both logs, as every replay that checks every seal
  does.
- These checks reach only as far as the vault's checkpoints and the posted heads. Within that reach,
  whoever runs the trading server can choose after the fact whether its own recent instructions
  happened. It can do so by holding a sync, or by cutting the log back, as the items below describe.
- **Holding a sync.** The host can hold a batch's sync to disk while it watches the market. It can
  then let the sync finish, or kill the trading server. Until the batch is durable, nobody outside
  has seen it, and a batch that the restarted log lacks never happened.
- Once the oldest unsynced batch has waited 5 seconds, the trading server accepts no further request
  and raises the Critical alert `log_sync_held`. Nothing is timestamped behind a held batch, so a
  hold of the log's disk alone is raised within 5 seconds.
- The log's batch syncs also wait behind other writers' buffered data on their disk. A flush of
  hundreds of megabytes held them for 200 ms to over a second. A production build therefore rejects
  a log directory on the same device as any of these:
  - the history index;
  - the marks cache;
  - the recovery caches;
  - the daily snapshots.
- The check reads device ids at load, so it does not see two volumes that share one physical drive.
- The alert's webhook notification is first written to the alert outbox, on the same disk. A hold of
  the whole disk therefore delays the notification, and a kill during the hold loses it.
- During such a hold, the `engine_log_sync_held` gauge, served from memory on the metrics listener,
  reports the hold (`EngineLogSyncHeld`). A host that holds the disk can also answer for that
  listener.
- **Disk space.** The trading server reports each store's bytes and each data volume's free space.
  It raises `disk_space_low`, `disk_space_critical` and `storage_unreadable` from them. The host
  reports the sizes and its clock times the growth, so a host can show a volume as empty or full.
- The disk figures are for the operator, who runs the host. No engine rule, checkpoint, client
  answer or signature depends on them. A host that fills or stalls the log's disk is caught by
  `log_sync_held`, not by these figures.
- Four writes run on the thread that processes instructions, outside the 5-second limit. A hold
  there also stops sequencing, and raises `sequencer_stalled`. The four writes are these:
  - the sync that writes a recovery snapshot to disk;
  - the upkeep of the segment catalog that each checkpoint triggers;
  - the catalog update that a segment rotation makes;
  - the sealing of the log's tail segment for a handover.
- What a hold can gain the host is limited as its ordinary trading is. Its instructions are still
  priced at their timestamps under the size, stress and toxicity rules. The house's exposure caps
  still limit what it can open.
- A hold lasts only as long as the host stalls every reply and every new stream entry, which every
  client sees. The signed heartbeats keep naming the old head, unless the host also holds the
  network.
- Posting log heads does not close this gap, because nothing anchors a batch before it is released.
  A host that kills the trading server before a post can withhold that post too.
- **Cutting the log back.** The host can cut the log back and restart the trading server, erasing
  instructions that it had already answered and streamed. With `[log_heads]`, a cut goes undetected
  only if it removes nothing at or below the latest posted head.
- Heads are posted at most once per `log_heads.interval`, which is an hour by default, and only when
  the head has moved. While a turn names the operator, heads are posted twice per heartbeat interval
  instead, as [liveness and promotion](#liveness-and-promotion) describes.
- To pass unnoticed, a cut must fall near the log's end. It must fall within about one posting
  interval, plus the time to include a post on chain. A host that stalls or withholds the poster's
  submissions extends that window by however long the tail stays unposted.
- The running trading server adopts an on-chain head as the parent of its next post only on one
  condition. The head's digest must be the one that its own log holds at that sequence number. That
  is because a second copy of the key signs correctly too.
- A head at a sequence number for which the server retains no digest is not adopted. The server's
  posts then fail (`log_head_post_failed`), and the head stalls (`log_head_stalled`), until a
  restart checks the posted head against the whole log.
- `log_head_stalled` is raised once the head has not advanced for three posting intervals, or for
  two with `operator.rotation_enabled`. While a turn names the operator, a posting interval is half
  a heartbeat interval, so the alert is raised after one heartbeat interval.
- The count runs in trusted time from a timestamp that recovery authenticates. That timestamp is the
  timestamp of the head that startup checked. While no signer epoch of this key holds a head, it is
  the timestamp of the checkpoint that the vault has finalized.
- The count starts once the restarted poster's first post has had a posting interval to be included.
- Neither cutting the log back, nor restarting less often than once per posting interval, therefore
  keeps the alarm quiet. A host may restart the trading server more often, with each stop shorter
  than the minute after which the alert for a stopped trading server fires. That does keep
  `log_head_stalled` quiet.
- Blocked submissions still raise `log_head_post_failed`, and every start is logged.
- While no signer epoch of this key holds a head, the limit on a cut is the limit of the
  vault-finalized checkpoint, as without `[log_heads]`. A restart then counts from the newest such
  checkpoint. Restarts spaced more closely than the number of posting intervals that the alarm
  counts therefore keep it quiet while checkpoints finalize.
- Without `[log_heads]`, a cut goes undetected only if it removes nothing at or below the latest
  checkpoint that the vault has finalized. A cut below a later checkpoint that the vault accepted
  but has not yet finalized shows when the checkpoint poster next compares a checkpoint with the
  vault. The first such conflict raises the Warning `checkpoint_post_failed`, and a repeat raises
  the Critical `checkpoint_conflict`.
- A cut after the latest checkpoint that the vault accepted goes unnoticed by the trading server.
  Checkpoints go out about once per finality delay of the custody chain.
- A cut that goes unnoticed can erase about two finality delays of instructions while checkpoint
  delivery is healthy. A host that stalls or withholds the poster's submissions extends the window
  by however long the tail stays unanchored.
- Clients keep the signed replies and frames that they received, but the trading server does not
  compare them with the restarted log.
- **Segment boundaries.** A crash can leave the log's newest segment empty, because a segment is
  listed before its first instruction is durable. A checkpoint, a payout authorization or an
  inherited withdrawal's signature must follow an instruction in its segment. The trading server
  therefore writes none of them until the next instruction is sequenced.
- A host that times a crash there can delay those entries until then. It cannot erase or reorder any
  of them by doing so, and the delayed entries are written afterwards.
- **A standby's check.** A standby compares the operator's signed stream with its copy of the log.
  It takes an instruction only when its seal continues the copy, and is the followed enclave's, or
  one that a checkpoint in the copy names. History sealed before a handover therefore still extends
  the copy.
- Each stream that a standby resumes must first repeat the copy's last instruction and every entry
  after it exactly. Each signature and signing key is compared as the bytes it holds.
- **A standby's cold start.** A standby backfills completed segments from the archive, its bucket
  and its mirrors first. These are checked only by hash, against the manifest that the answering
  origin served. Before the standby first follows onto them, it replays them as its takeover would
  replay them.
- A copy that does not replay, or that a mirror cut short of its first checkpoint, is set aside. The
  standby raises the Critical alert `standby_backfill_refused`, and backfills again from the
  operator alone.
- The operator's log may no longer hold what the standby copied. The signs of that are a signed
  heartbeat behind the copy, a repeated instruction that differs, or an instruction that does not
  chain.
- On those signs, the standby raises the Critical alert `operator_log_rollback` through its own
  alert routing, naming the range. It keeps its copy unchanged, to restore from.
- The standby's check reaches only as far as what it received. It therefore detects only a cut that
  removes instructions it had received.
- **Signer changes.** Posted heads are kept per signer epoch, and a new signer epoch starts with no
  posted head. A standby's takeover, which drops the outgoing key's tail by design, is therefore not
  rejected.
- **Rollbacks.** When a cut back to a checkpoint drops instructions, it keeps the rollback in a file
  beside the log, synced before the cut runs. Examples of such cuts are a standby's cut at its
  takeover, and a takeover's first start under the new key. A cut that drops no instruction keeps no
  rollback, and the start then records none.
- The rollback's file names the checkpoint and the span of sequenced time dropped. A later cut keeps
  the span running to the later end.
- The start records a kept rollback as its first instruction, before the catch-up that its gap owes.
  On a log whose version does not record one yet, it records it right after the activation that
  brings that version. Every market then reopens through its pre-open window, in which nothing
  executes.
- A later start removes the rollback's file once the log records the rollback.
- The rollback file is host storage. A start honours it only when three things hold:
  - the log holds its checkpoint at its root. Where the log holds no checkpoint at its sequence
    number, as after a promotion's cut, the log holds a `pq` seal there instead;
  - the instruction at that sequence number carries the timestamp that the rollback file names;
  - only the trading server's own administrative instructions follow.
- A host that forges a rollback file can hold the markets in their windows, as stopping the server
  would, and name that span in the notice. A host that deletes the file before the start leaves the
  rollback unrecorded.
- A promoted member resumes from its copy, cut back to the outgoing signing key's last seal rather
  than to the vault's checkpoint. That cut is a rollback too. It drops the few seconds of
  acknowledged instructions that "Log heads, confirmations and promotions" describes, when there are
  any.
- When that cut drops instructions, the member keeps the rollback beside the copy before the cut
  runs.
- The member's rollback record names the seal's instruction in place of a checkpoint, and no root.
  The member records the rollback as its first instruction, with the state root at which its own
  replica stands, and keeps that root beside the copy for every later start. Every market then
  reopens through its window.
- Where the log holds no checkpoint at the record's sequence number, the record stands on a seal
  there and a root, which a later start takes from the file. A host that changes the file can hold
  the windows, name the span, and name another root in the notice. A promotion whose cut drops
  nothing records no rollback.
- A key that `setSigner` reinstalls, as after the guardian retires it, also starts a new, empty
  epoch. While that epoch holds no head, startup checks the newest head that any earlier epoch of
  the key holds, at one block that the custody quorum agrees on. The reinstalled key's own earlier
  head therefore still binds its log.
- A promoted member checks its log against the vault at the latest block, not at finality, because
  it starts before its promotion is final. It accepts the vault's latest checkpoint when that is the
  checkpoint that its promotion fixed, or one that its own key signed.
- The trading server trusts the RPC endpoint that carries its checkpoints for the vault's state. The
  deposit quorum does not protect that endpoint. A checkpoint signature's named signing key must be
  checked against a trusted attestation or the vault's authorized signing key.
- **Snapshots and local stores.** Optional recovery snapshots require attested signing-key pins,
  provisioned independently. Each pin is an enclave's address and its ML-DSA-65 key's PQ key id. A
  signature under a pin authenticates the complete snapshot, its deployment and its checkpoint.
- A recovery cache, a history head and a catalog head each count only when both halves of their
  signature verify under a pin. The ECDSA signature must recover the pinned address, over a digest
  that names the key id. The ML-DSA-65 signature must verify under the key that the file carries,
  whose id the pin names.
- A recovery cache, history head or catalog head signed with ECDSA alone, as an earlier release
  wrote them, is ignored under `snapshot_rejected` or `history_head_rejected`. The start then
  replays the whole log.
- A recovery snapshot also carries each withdrawal approval still unpaid at its checkpoint, with the
  latest authorization that the log holds for it. It leaves out the approvals that custody's
  finalized evidence showed paid.
- A start from a recovery snapshot checks each authorization logged after the checkpoint against the
  pinned signing key, and against a checkpoint root that the snapshot or the log holds. It does not
  check them against the vault's signer-epoch history, which only a full replay reads.
- With recovery snapshots, account history and the segment catalog are read and updated only through
  proofs against roots that the trading server signed.
- A snapshot's account history may trail its checkpoint. A start then hashes the log's instructions
  between them onto the history's signed instruction-prefix digest. It requires the snapshot's
  signed digest, and rejects the snapshot otherwise.
- The history index takes the instructions between a snapshot's account history and its checkpoint
  again from the log, through the segment catalog's proofs.
- The signatures of these local stores establish integrity, not freshness. The same independent
  check against custody therefore applies. A full `engine replay` checks the log segments that a
  snapshot skipped.
- A read of the authenticated account history checks each value, and each node along its proof,
  against the signed root. A stored node that no read or update uses is checked by the next update
  that rewrites its parent. Corruption there is therefore found then, and not before.
- The history file finds a namespace's rows by a small number that it keeps beside them. A host that
  changes that number makes reads find other rows. Those rows fail their proofs, as any rewritten
  row does.
- The host can withhold, omit or replace the daily snapshots that it serves. A day on which its
  writer is still busy with the last snapshot has none.
- A replay in ranges accepts a snapshot only at a checkpoint that the log holds. These faults
  therefore make the replay slower, down to a whole replay, and never make it accept a state that
  the log does not produce.
- The alert outbox keeps alert notifications on the host's disk. It checks their schema and rows,
  but cannot detect their deletion or rollback. Its age budget across restarts uses the host clock.
- Without recovery snapshots, the account history index is read from the host's disk with only its
  schema and integrity checked, and its rows are not authenticated. It is matched to the log by one
  instruction, the newest that it has taken.
- Each page that the history endpoint serves states, in `retained_from_ms`, where its history
  begins. That time is the newest indexed instruction's timestamp, less the retention period. A
  start checks that the index records that instruction's own timestamp.
- SQLite reads the history index in defensive mode. Each event that it serves names its place in the
  log, where anyone can check it.
- An index behind the daily snapshot that a start went on from catches up through the host's
  segments before the snapshot. An example is an index rebuilt after its directory was removed. The
  start did not check those segments.
- The index derives a rollover's financing rows in that stretch from those unchecked segments. The
  index trusts the host's disk either way.

## The log's archive

With `[archive]`, the trading server keeps the log in a bucket in object storage as well as on its
host, so the log stays public whatever the host keeps.

### Ranges and their upload

The bucket holds the log in ranges of 10,000 sequence numbers, each compressed with zstd. Each range
sits at a key named for its custody chain, its vault and its first sequence number, so no two logs
share a key.

A range holds the lines of every entry whose sequence number it covers, in log order. Every trading
server therefore builds the same bytes for it, however its own segment files are cut. A read-back
counts as the same range when it holds the same entries, even if their JSON bytes differ. A copy
backfilled from another archive may encode them with different bytes.

The trading server uploads a range only once the vault has finalized a checkpoint past the range's
last sequence number. The trading server's own copy of the log must hold that checkpoint at the
vault's root. Nothing at or below that checkpoint is ever rewritten in the vault's history. A copy
that holds another history after an earlier checkpoint uploads none of it.

The trading server builds a range only from segments checked against the listing that its log writer
publishes. It counts the range as archived only once a read of its object from the bucket's public
origin decompresses to those entries. That read runs over TLS that ends in the enclave.

Every upload is create-only. The bucket's lock keeps each object under `log/` from being replaced or
deleted, whoever holds the keys.

The trading server writes keys of three kinds:

- a range's key, worked out from its first sequence number;
- a tail piece's key, described below, worked out from its checkpoint's sequence number and root and
  from its own first sequence number;
- a daily snapshot's key under `snapshots/<chain id>/<vault>/`, named by the offset that its
  manifest line gives.

Each upload rejects, before any request, a key that is not a plain file name directly under its own
prefix. A tail's prefix is the directory named for its checkpoint. No name that the host writes
therefore leads an upload out of its prefix, or onto another object's key. The bucket is not
trusted. A reader replays what it reads, as it does any copy of the log.

### Reading from the bucket

Readers take the log from the bucket's public origin themselves, and the enclave relays none of it.
A listed segment that the host no longer holds is redirected to the bucket's object for the range
that holds its first sequence number.

A reader works out each key it needs from the sequence numbers it needs. It checks each range that
it reads. The range must decompress within a limit, and it must hold its own sequence numbers in
order, from the first. A segment rebuilt from the ranges is taken only if its length and SHA-256
equal its manifest line, as for a segment that a trading server or a mirror serves.

A copy built from the rebuilt segments then replays before anything relies on it. That holds for a
standby's and a member's copy, a successor's copy at a handover, and a replay from the archive's
URL. The replay checks the command seals, the links, and the checkpoint signatures by recorded
signing keys. With `--custody-config`, it also checks the vault's history.

Backfills read the bucket first. On any failure, they fall back to the trading servers' origins,
mirrors first.

A `404` for a key that a reader needs means that the object is missing, never that the log ends
there. A cache in front of the bucket can answer a stale `404`. Past one, the reader asks the
trading servers first, and asks the bucket again for a segment that no trading server serves. For a
segment that no source serves, the reader raises `archive_segment_missing`, and the read fails.

### Checkpoint tails

The bucket alone holds the log through the vault's latest checkpoint. That is what the exit needs
once every operator's host is gone.

The ranges stop below the vault's finalized checkpoint. The vault's latest checkpoint is one of the
checkpoints that the trading server holds from that one on. A paced checkpoint is signed only once
its parent is final. A handover's, a shutdown's or a protocol activation's checkpoint may come
between the finalized checkpoint and the latest one.

For each of those checkpoints, the trading server uploads the checkpoint's tail. A tail is made of
pieces shaped and named as ranges, under a key named for the checkpoint's sequence number and root.
The pieces run from the first range that the bucket lacks to the checkpoint's own range. The
checkpoint's own piece ends with the checkpoint's entry.

The trading server finds the checkpoints by reading its log as the log writer publishes it. It
checks the open segment's flushed prefix against the hash that the writer publishes. It uploads a
tail as soon as its log holds the checkpoint, before the vault has it. Each piece is create-only,
and is counted only once a read from the public origin gives back the same entries.

A reader takes the vault's `latestSeq` and `latestRoot`. It reads the bucket's ranges until the
first that the bucket lacks, and the tail's pieces from there. It keeps the lines up to the
checkpoint's entry, whose root must be the vault's. The log that it builds then replays, its
commands rebuilding that root, before `engine exit-proof` builds a proof from it.

A checkpoint that the vault never takes, such as a superseded copy's, is stored under a key that
names its own root. No reader derives that key from the vault. A tail that still waits once the
vault has finalized a later checkpoint is dropped. A copy that has stopped at a range that reads
back otherwise, or that the vault's history has superseded, uploads no tail.

### The local window

`archive.local_window` is a length of sequenced time. The host keeps that length of the log, and
leaves the rest to the bucket. A completed segment leaves the host, oldest first, only when all of
these hold:

- The bucket holds every range that the segment holds sequence numbers of, as the trading server's
  own uploader counts them.
- Every command of the segment is older than the window. The window is counted back from the newest
  segment's first command, by the log's own timestamps and never by the host's clock.
- The segment ends before the checkpoint of the newest daily snapshot that a start may go on from.
  It also ends before the checkpoint of the newest snapshot that is older than the history index's
  retention period and whose file matches the hash in its manifest line.
- A read of its sequence numbers from the bucket's public origin, made just before it leaves, gives
  back the bytes that its manifest line names.
- No reader of the log inside the trading server holds it. The removal checks this under the lock
  under which a reader takes its hold.

A stream client's backfill takes no hold, so a client cannot keep a segment on the host. A backfill
that reaches a removed segment fails, naming the archive.

The archive therefore holds every segment that the window removes, as its manifest line names it.
These segments stay on the host:

- a segment holding a sequence number of a range that is not yet whole, or not yet finalized;
- a segment whose commands the bucket holds only in a checkpoint's tail.

A log that stops for good therefore keeps its last segments.

A listed segment that the host must keep and lacks is put back from the bucket or a mirror. It is
taken only as its manifest line names it. For a segment that no source gives back, the trading
server raises `log_segment_missing`.

A start that replays the whole log first puts back every segment that the window removed, from the
bucket. So does a member's replica built from its whole copy. Each replays the restored segments as
it replays any copy.

Known limits:

- The host can withhold an upload or its read-back. The trading server then never counts the range
  as archived, and raises `archive_upload_lagging`. This never makes the trading server wait.
- While an upload is withheld, the host keeps every segment that the bucket does not hold.
- The host can remove any segment itself, as it can alter any file. The window adds no way to lose
  one, because a segment that the window removes is in the bucket as its manifest line names it.
- For a segment that the host removes before the bucket holds it, the trading server raises
  `log_segment_missing`. The alert lasts until a member's copy uploads its ranges, or a mirror
  serves it.
- The endpoint, the bucket and the public origin are in the attested configuration. The host cannot
  therefore point uploads or their read-backs elsewhere. The trading server signs uploads at the
  host's clock, so a skewed clock only makes the bucket reject them.
- The trading server takes the vault's finalized checkpoint, its sequence number and root, from the
  checkpoint endpoint. It trusts that endpoint for the vault's state, as the checkpoint poster does.
- An endpoint may name a checkpoint that the vault has not finalized, at the root that a trading
  server's own copy holds. A range can then be uploaded that a takeover rewrites. Every trading
  server then stops at that range with `archive_object_mismatch`, and none uploads a second version
  of it.
- A holder of the bucket's keys can create an object at a key that the trading server has yet to
  write, and the bucket's lock then keeps that object there. Only the deployment's owner and its
  members hold the keys.
- When a range's key holds an object that another party created early, the trading server never
  counts the range as archived. It raises `archive_object_mismatch`, uploads nothing past the range,
  and keeps the log on its host. Readers reject the object when they replay it.
- A segment file that the host altered or removed before its range's upload fails the listing check.
  The trading server uploads nothing past it until the file is restored.
- The trading server redirects a listed segment that its host no longer holds, whether or not its
  ranges are in the bucket yet. A reader then finds the object missing, raises
  `archive_segment_missing`, and fails. A host that drops a segment before its upload therefore
  denies readers that segment, but cannot alter it.
- A replay from the archive's URL checks only what the archive lists. Without `--custody-config`, an
  archive cut short, or a trading server that stops listing its last segments, replays to a shorter
  log. With `--custody-config`, a log that ends before the vault's finalized checkpoint fails as
  truncated.
- A rebuilt segment must hold exactly the bytes that its manifest line names, not only the same
  entries. The bucket's range may have been uploaded from a copy that encodes the entries with
  different bytes, as a copy backfilled from another archive may. The reader then takes the segment
  from a trading server, and fails where none holds it.
- The bucket holds the log through the vault's latest checkpoint only once that checkpoint's tail is
  up. A host may withhold the upload, or be gone before it. The bucket is then short of the vault's
  latest checkpoint until another member uploads the tail from its own copy.
- If every member's host is gone first, the bucket alone never holds the log through that
  checkpoint. A reader then fails, naming the object that it lacks. The trading server raises
  `archive_upload_lagging` once a tail has waited for `archive.lag_alert`.
- A tail starts at the first range that the bucket lacked when its uploader built it. A reader may
  meet a stale `404` from a cache for a range below that. It then fails, naming both objects, until
  the cache's entry expires.
- A holder of the bucket's keys can create a tail's object first, at a key that a reader derives
  from the vault, and the lock keeps that object there. Only the deployment's owner and its members
  hold the keys. The trading server then raises `archive_object_mismatch`, and uploads no more of
  that tail.
- A tail object that a holder of the bucket's keys created early is rejected by a reader's replay.
  The bucket alone therefore no longer serves that checkpoint.

## Deposits

The trading server credits a vault deposit only when a strict majority of at least three independent
RPC providers agree on the deposit, the block hashes and finality. The providers are the ones that
the configuration names. Reads are compared at the same block height. An empty answer for a range of
blocks counts only if the answering provider serves the range's final block.

A provider excluded by a poll's identity vote cannot vote again. Exclusion never lowers the
configured majority. A provider on the wrong chain is therefore rejected, even when a malicious
provider mirrors its answers.

A dissenting or unavailable provider raises an alert. A lost quorum raises a Critical alert and
pauses crediting, while trading continues.

A deposit can be traded once Arbitrum's sequencer has confirmed it. The trading server reads that
confirmation at the credit tag, `latest`, less the configured confirmations. The block that this
gives is the eligible head. A deposit's principal can be withdrawn only after Ethereum finality,
which the release tag, `finalized`, gives. A trading server with real attestation rejects any other
pair of tags.

Exact receipts, unfinalised principal and finalised scan progress are deterministic state in the
log. The host's scan cursor therefore cannot move them.

### Deposits only as receipts

Under vault custody, each deposit reaches the engine as a receipt of the vault's deposit. The
receipt carries the vault's deposit id, payer, beneficiary and amount. Under vault custody, the
trading server records in the log that the log accepts deposits only as receipts. This section calls
that the rule.

The trading server records the rule once, right before the activation that takes the log to protocol
version V125 or a later version. The rest of this section calls V125 the rule's version. The
[version list](../crates/core/src/protocol/versions.rs) describes it.

On a log that records the rule, the engine rejects every deposit instruction that carries a
reference of its own. The vault's deposit records hold no such reference. The one exception is the
genesis's house capital of zero, which a trading server under vault custody sends too. Only the mock
custody used for development sends other such instructions. The engine also rejects a retry of a
pending deposit that no receipt backs, so such a deposit is never credited.

On such a log, the engine rejects the activation of the rule's version while the log has a held or
pending deposit that no receipt backs. On any log, the engine also rejects that activation while a
held or pending deposit carries the reference of a receipt that does not back it. In the rule's
version and later, it also rejects a retry of such a pending deposit on any log.

When the engine rejects the activation on a log where votes do not govern, the trading server does
not start until its operator acts. Where votes govern, the engine rejects the vote's activation, and
the trading server keeps serving at the earlier version.

A trading server under vault custody does not start on a log at the rule's version or later that
does not record the rule. A trading server under mock custody does not start on a log that records
it. Under vault custody, the trading server never retries a pending deposit that no receipt backs,
on any log.

The rule has these limits:

- Before the record, a log keeps the earlier rules, under which such an instruction is held or left
  pending. The activation of the rule's version rejects a log that has one, and the trading server
  never credits one.
- The rule rests on the record, which only the trading server writes. A replay of the log accepts a
  log under vault custody that does not record it. Every trading server under vault custody rejects
  such a log at its start once the log runs the rule's version or later.

### The scan and its boundary

The scan reads each window of blocks once. A strict majority of the providers must agree on three
things:

- the window's deposits, together with the hash of its last block, which each provider reads before
  it reads the window's logs;
- the vault's deposit count in that block, read by its hash;
- the header of every block that a deposit is in, whose hash must be the deposit's.

The window's last block becomes the boundary.

Each poll reads the header of the boundary that it started from again, and compares its hash with
the one stored. Each provider reads that header after it reads the logs for the poll's window. The
quorum votes on the window and the boundary as one answer. No majority can therefore join a window
from one branch to a boundary from another. A window joins the scan only once its boundary holds.

A block's hash commits to its parent's, and so to every block below it. A reorganisation at or below
the boundary therefore changes the boundary's hash. A reorganisation above the boundary changes no
block that the scan had read.

On a mismatch, the scan goes back through the stored window ends, halving the stretch each time, to
the highest end that still matches. It reads again from there. The finalised frontier is the latest
finalised block that the scan has reached. A search back that a failed read stops sends the scan
back to that frontier instead, so a mismatch once seen is not forgotten. Reconciliation then moves
or reverses whatever the new chain does not hold.

A reorganisation deeper than every stored end sends the scan back to the finalised frontier. That
frontier's header is read each poll, and a change to it is rejected as inconsistent.

One read of the boundary's header per poll therefore detects every reorganisation of blocks that the
scan has read and that is still in place at the poll. Reading every block's header found the same
reorganisations, and a block with no deposit changes no state.

The boundary read does not catch one case. A strict majority of providers may each answer one poll's
window from a new branch. Each may then answer the boundary, read after the window in the same
answer, from the branch that the scan holds. Backends behind a load balancer can do so during a
reorganisation. The stored window ends then come from two branches, and the next boundary read
matches only the newer one.

### Release at finality

Principal is therefore released only in one of two cases:

- against the block that the release tag names;
- against the scan's end, when the headers above the end, read through the quorum, link it to that
  block.

The trading server executes its reads in that block by its hash. A scan that differs from the chain
to which the tag commits is therefore never released.

The finalised frontier moves only to that block, once the scan covers it. Before it moves, the
trading server reads these, in that block:

- the vault's deposit count;
- the vault's record of every deposit that it releases: the payer, amount and beneficiary;
- the header of every block that such a deposit is in.

On any difference, the trading server scans again from the finalised frontier. A deposit credited
from a window that straddled a reorganisation is therefore reversed or moved, as after any
reorganisation before finality, and never released. So is a deposit credited from providers that
answered from a branch that the release tag has left. This happens at the latest once the release
tag passes the deposit's block.

### Reversals and moves

When the quorum proves that a deposit was reversed before finality, the engine debits it once and
raises a Critical alert. It then runs the usual close-out, writing off against the house any loss on
an account left with no positions. Positions without a price wait for one, and a negative house net
asset value does not halt trading.

A deposit is treated as reversed only when the chain has dropped it. An orphaned deposit is debited
only if no replacement appears up to the eligible head.

A reorganisation may include a deposit again in another block, with the same beneficiary and amount.
The deposit then moves to its replacement receipt, even at a changed log index or a changed vault
deposit id.

A reorganisation that includes another deposit ahead of credited ones shifts each of them to a later
id. The trading server therefore applies all of one reorganisation's moves in a single command. In
that command, every replaced receipt leaves its id before any replacement takes one. No deposit that
is still on the chain is debited or closed out for holding an id that another deposit now has.

The engine rejects a credit or move that would use an id that a live receipt holds. A live receipt
is one that no reversal or move has removed. The engine also rejects a credit or move above the
finalised frontier that would use an id below the frontier's deposit count. Each such id belongs to
a deposit at or below the frontier.

Each moved deposit's cash nets out, and a Critical alert is still raised for each replaced receipt.
The trading server sequences none of a reorganisation's changes until each orphaned deposit is
resolved. An orphaned deposit is resolved in one of two ways. It is paired with its replacement, or
the scan reaches the eligible head and finds that it was dropped.

### A deposit that returns

The chain can drop a deposit at the eligible head, and include the same transaction again a few
blocks later. The reversal may then have left the client's account below zero. The house may have
written that shortfall off, at once or after a market that could not trade reopened.

The engine keeps each dropped deposit against its account, and records every later write-off against
that account. The same deposit, with the same beneficiary and amount, may be credited again. The
engine then repays the house, from its principal, the write-offs recorded since the deposit was
dropped that no other returning deposit has repaid.

The client keeps no loss that the house absorbed while the deposit was missing. The client pays
nothing for a write-off from before the deposit was dropped, and repays each write-off once.

### The signing hold

A reversal opens a signing hold, under which no state root is signed until the next finalised
custody frontier. The trading server sequences that frontier only after every change of the scan.
The deposits in a signed root therefore always match the chain at that frontier. No intermediate
state between a reorganisation's first change and the next frontier is ever committed to a signed
root.

The state root also commits the indexes that deposit instructions and withdrawal approvals read.
Each vault deposit has a deposit id, which the vault assigns in order. The indexes hold the
following:

- the receipt that holds each deposit id above the finalised frontier;
- the receipts that still await Ethereum finality, in block order;
- each deposit that screening holds permanently, such as one from a sanctioned address;
- each deposit id above the frontier that no receipt holds, with the amount last recorded for it;
- for each transaction, how many deposits credited before receipts were recorded still await their
  receipt;
- each queued withdrawal by its place in the queue, with the place of the queue's head.

### The exit terms

The state root also commits the exit terms, which are the deposit figures that the vault uses when
[the exit](#withdrawals-and-the-exit) starts.

A checkpoint's [challenge window](#the-challenge-window-and-the-cap) is the time after it is posted
during which nothing proven against it is paid. When a checkpoint has passed its window, the exit
runs against the state root of the latest such checkpoint. This page calls that root the exit's
root.

Whoever starts the exit submits the exit terms with a proof against the exit's root. The vault
checks the proof. It then uses the terms to set its reserves, which steps 1 to 7 below describe. A
later proof that a receipt does not match the vault's record can change the reserves.

An exit claim is what the exit's root shows that the vault owes an account as a client. It includes
the account's equity and its unpaid withdrawals. The claim window is the fixed period after the exit
starts, during which anyone can prove an exit claim for an account. It is 30 days at launch.

After the claim window, the vault pays the exit claims from the USDC that remains after its
reserves. If that USDC falls short, each exit claim is paid the same fraction of its amount. The
exit also registers unpaid distributions, which it pays only from what the exit claims leave.

Several of the exit's refunds depend on whether a deposit records a payer. A deposit made to the
vault records its payer, which is the address that sent the USDC. USDC can also reach the vault
outside a deposit, such as by a direct transfer. Anyone can then book that surplus as house capital.
The vault records it as a deposit with an id but no payer.

The trading server never credits a booked surplus, because screening holds it permanently. The vault
never refunds a booked surplus either, because its record has no payer.

The table below lists the figures that the exit terms contain. `GET /v1/accounts/{address}/exit`
returns the exit terms with their proof, whatever account it names. The response's `terms` object
holds that proof, and its own `terms` field holds the figures. The table gives each figure's field
there. It also gives the field in the `ExitTerms` structure that the vault's `startExit` function
takes when anyone starts the exit.

| Figure | API field | Vault field | What it is |
|---|---|---|---|
| Frontier count | `deposit_base` | `depositBase` | The frontier count is the deposit count at the finalised frontier. Every deposit id below it has a finalised receipt. |
| Deposit cursor | `deposit_cursor` | `depositCursor` | The cursor is one past the highest deposit id that a live receipt above the finalised frontier holds. It is never below the frontier count. When no live receipt is above the finalised frontier, the cursor is the frontier count. |
| Pending principal | `pending` | `pending` | The pending principal is the total of the pending deposits. A pending deposit is one that the trading server has not credited and may still credit, such as one for an account that has not yet declared its eligibility. |
| Held principal | `held` | `held` | The held principal is the total of the deposits that screening holds permanently. |
| Receipt principal | `held_receipts` | `heldReceipts` | The receipt principal is the total of the live receipts above the finalised frontier. |
| Listed missing ids | `gaps` | `gaps` | The span is the deposit ids from the frontier count up to, but not including, the cursor. A missing id is an id in the span that no live receipt holds. The terms list up to 64 missing ids. They are the lowest ones, in increasing order. |
| Unlisted principal | `unheld` | `unheld` | The unlisted principal is a total over the missing ids that the terms do not list. Each such id adds the amount of the last receipt that held it. An id that no receipt ever held adds nothing. |

Missing ids arise only while the trading server is still applying a reorganisation. The signing hold
keeps them out of every root that the trading server signs. A faulty or compromised trading server
could still sign a root during the hold. Steps 5 to 7 below show how the vault handles the missing
ids in such a root.

When an exit with a root starts, the vault does the following with the exit terms:

1. It lowers the cursor to its own deposit count, if that count is lower. It rejects the exit terms
   if the frontier count is then above the cursor.
2. It reserves a refund for every deposit that has a payer and whose id is at least the cursor.
3. It reserves the pending principal, to refund each pending deposit to its payer.
4. It reserves the held principal, and refunds none of it.
5. It reserves a refund for the deposit at each listed missing id below the cursor, if that deposit
   has a payer. The refund is the amount in the vault's own deposit record.
6. It totals its own records of every deposit in the span, including booked surpluses. It subtracts
   the receipt principal, and the listed ids' principal as its own records hold it, from that total.
   What is left is the remainder.
7. It reserves the larger of the remainder and the unlisted principal. The vault keeps that reserve
   out of the funds that pay exit claims.

The remainder is the principal that neither the receipt principal nor the listed ids account for.
Like the unlisted principal, it estimates the principal at the missing ids that the terms do not
list, but from the vault's own records. A receipt whose amount differs from the vault's record at
its id changes the remainder by the difference. The remainder can therefore be negative.

[The exit](#the-exit) describes an exit with no root, and the refund of a deposit whose receipt does
not match the vault's record. When anyone proves such a mismatch, the vault adds the receipt's
amount back to the remainder of step 6, and takes out the amount that it records at that id. It also
releases a pending or held receipt's reservation, and refunds the deposit at that id if it has a
payer.

A credit, a reversal or a replacement reads its own deposit's index entries. Each such instruction
then refreshes the exit terms. The refresh reads the entries of deposit ids that no receipt holds.
It reads those that the instruction changes, and those between the highest deposit id that a
receipt holds before the instruction and after it. The refresh also reads the missing ids that the
exit terms list.

Anyone who checks one such instruction needs those entries, not every receipt the state holds. The
exit terms change only with an instruction that changes a receipt or the finalised frontier.

### Known limits of deposits

- The quorum's guarantee assumes that an honest majority of providers serves the intended chain and
  token. Endpoint independence alone cannot establish that. A compromised majority is trusted, and
  the independence of the providers' operators cannot be verified by machine.
- The vault, its token, the provider endpoints and the finality tag come from the host-supplied
  configuration. Only a verifier holding a published copy of that configuration can check it against
  the attested configuration hash.
- Reversals before finality, and the handling of a missing quorum, are in scope.
- In a log from before deposit finality, a host cursor decides which blocks are scanned, and
  advancing it can skip deposits. Checkpoint reconciliation detects the resulting mismatch in the
  deposit count. It escalates after its configured catch-up deadline.
- When such a log activates deposit finality, its EVM credits gain no finality from their old tag,
  their credit status, the host cursor, or a change of configuration. Activation records their
  verified credit ledger, and locks unresolved principal without crediting cash again. An exact
  proof of the canonical receipt, or withdrawal finality, releases each lock independently.
- Missing or ambiguous historical identity keeps that principal locked, with a Critical alert. An
  adopted receipt takes the normal reversal path.
- Before it opens the log for writing, recovery signs a stranded legacy approval that consumes
  unresolved principal only once an independent proof of finality succeeds.
- Inherited unsigned approvals keep their authenticated approval prefix across activation. Later
  funding needs checkpoint coverage of its own sequence before its signature is released. A proof of
  finality authorizes only the inherited obligations that it proves safe, and never applies cash
  again.

## Withdrawals and the exit

A checkpoint is signed as `engine.checkpoint.v3`, with both halves of the hybrid signature. It signs
the vault, the sequence number and the state root. It also signs the parent's sequence number and
root, and these values:

- the cumulative command prefix after its last command, and a root over the prefix points through
  its interval. These commit the checkpoint to the log that produced its root;
- the timestamp, in milliseconds, of its last command;
- a digest of the input counters that its state consumed (see [input counters](#input-counters)), zero while the
  engine counts none;
- the vault signer epoch that it was signed under;
- the assignment that it was signed under, described below;
- the command seal chain's link at its last command.

The assignment is the taken turn and its position, while that turn is the current one. It comes with
the release and generation in which the enclave's keys are sealed, as a log head binds them. While
no turn is current, the turn and position are zeros, and the release and generation are still those
in which the keys are sealed. A trading server with no sealed keys names zeros.

Every checkpoint therefore names the release that made it, which selects the release's guest in a
replay dispute. A replay checks the turn and position. The vault stores the release and generation
as signed, and neither a replay nor the checkpoint store checks them. The schedule's revisions of
the assignment are the record to compare them with.

The vault's checkpoint store rejects a checkpoint whose timestamp is more than its tolerance ahead
of the block's time. It also rejects one more than its tolerance behind, unless the checkpoint
covers exactly the interval cap. The tolerance is 15 minutes at launch. A checkpoint therefore
cannot claim a time more than the tolerance later than the chain's, and only a full interval can
claim one more than the tolerance earlier.

The store also rejects a timestamp earlier than its parent's, and an epoch that is not the vault's
current one.

The limit applies to the last command's timestamp only. The timestamps of earlier commands are known
only to be no later than it.

The vault may reject a checkpoint for good. Either its epoch has passed, or the finalized block's
time is past its timestamp by more than the tolerance and it covers less than the interval cap. Such
a checkpoint is superseded. The trading server records that durably before anything else. It drops
the checkpoint and every checkpoint signed over it, and raises the Warning `checkpoint_superseded`.

The trading server then signs its next checkpoint over the superseded checkpoint's parent, with one
exception. The superseded checkpoint may follow the last final checkpoint directly, or through
checkpoints that each cover exactly the interval cap. The next is then signed over the newest link
of the chain counted from its parent, if there is one, as
[Checks against the vault](#checks-against-the-vault) describes.

A restart never posts the superseded checkpoint again.

A checkpoint is superseded only once a finalized block shows that the vault can no longer take it.
Supersession is therefore recorded one finality delay after the checkpoint's timestamp falls
outside the tolerance.

`engine replay` checks these fields of each such checkpoint against its replay:

- the prefix and the points root;
- the timestamp and the inputs digest;
- the seal link;
- the epoch and the assignment.

With `--custody-config`, it also checks them against the store's stored fields.

The vault pays a withdrawal only when all of these hold:

- the current signing key authorized it, in the current signer epoch;
- its account nonce has not been used;
- it is presented within 24 hours of signing;
- a proof shows that its approval is included in an accepted root;
- that root's checkpoint is settled, which means its challenge window has passed and no hold is on
  it or an earlier checkpoint;
- while the checkpoint is younger than a day, the payment fits the cap, as
  [the challenge window and the cap](#the-challenge-window-and-the-cap) describes.

A withdrawal signature never settles its approval. Finalized evidence that the custody nonce was
used settles it. Replay clears an approval on that evidence only with an independently trusted
signing key and deployment.

An expired authorization is replaced only on its account's signed request, which access screening
checks like a new withdrawal. It is never replaced by a signing-key rotation, on a schedule, or on
restart. A rotation replaces only an authorization that is still usable, and the vault rejects
retired epochs at once.

The history of accepted checkpoints authenticates historical roots. The immutable history of signer
epochs independently authenticates reissues against older roots, during recovery and replay against
custody. The tail of checkpoints that the vault has not yet anchored still requires the current
signing key.

Startup, and the release of signed withdrawals, use custody's release tag, independently of the
credit tag and its confirmation depth. Inclusion in the latest block alone never authorizes a
release.

New withdrawals pause while the deposits that the latest finalized checkpoint counts are not proven
against the vault's canonical deposit receipts. They resume once the trading server reconciles a
checkpoint whose deposits are proven. A failed chain read never lifts a pause, or erases a proved
divergence. A trading server with real attestation and EVM custody requires `[checkpoints]`, which
provides this protection.

### The exit

Anyone can start the permanent exit once the latest checkpoint past its challenge window was posted
an exit period ago. The exit period is 14 days at launch. The exit runs against the root of the
latest settled checkpoint. A checkpoint still inside its window neither becomes the exit's root nor
holds the exit off. A held checkpoint past its window never becomes the exit's root, but its posting
still starts the exit period.

The exit ends signed withdrawals and distribution claims, and it ends checkpoints and deposits. It
registers claims proven against that root during [the claim window](#the-exit-terms).

While no checkpoint has passed its window, the exit can start an exit period after the vault's
deployment. Such an exit has no root, so the vault checks none of the exit terms and reserves
nothing from them. Only the frontier count can still affect the start. Whoever starts the exit
should give a frontier count of zero, because a higher one can make the start fail. Such an exit
refunds every deposit that has a payer to that payer, and registers no claims.

The exit adds a deposit's unfinalised principal to a claim only where the vault's own record of the
deposit matches the credit that the root commits for it. The record must have the same payer, amount
and beneficiary.

The section on [the exit terms](#the-exit-terms) defines them and the missing ids that this section
uses. It also describes what the vault reserves with the terms when the exit starts. The exit
refunds each of these deposits to its payer, if the deposit has one:

- each deposit that the root holds as pending;
- each deposit whose id is at least the exit terms' cursor;
- the deposit at each missing id that the exit terms list.

During the claim window, anyone can prove that a credited, pending or held receipt in the root does
not match the vault's record at its id. The vault then refunds the deposit that it records at that
id to its payer, if that deposit has one. A receipt that a reorganisation removed is therefore not
paid from other clients' funds.

Known limits:

- A faulty or compromised trading server could sign a root during the signing hold. If that root has
  more than 64 missing ids, the terms list only the lowest 64. A deposit at an unlisted one is
  neither refunded nor paid as a claim. Its principal stays in the vault, in the reserve of step 7
  of [the exit terms](#the-exit-terms). A receipt that claims more than the vault records at its id
  can lower that reserve, until anyone proves the mismatch during the claim window.
- During a daily turn whose set names two or more members, each withdrawal needs a check by another
  member. The enclave signs a withdrawal only after such a check covers its approval.
  [The log check before withdrawals](#the-log-check-before-withdrawals) describes it.
- Every USDC payout that the vault makes depends on USDC's issuer. The payouts are these:
  - withdrawals and distribution claims;
  - exit claims and deposit refunds;
  - the release of the house remainder.
- Each payout reverts unless the vault's balance falls, and the recipient's rises, by exactly the
  amount sent. The token address is immutable. If the issuer adds a transfer fee, pauses the token
  or blocks the vault's address, every payout reverts, including the exit's.
- Neither the operator nor the timelock can work around that, as the token cannot be changed once
  the vault is deployed. The exact-transfer check is deliberate. It stops a fee from being paid out
  of other clients' funds.

## The challenge window and the cap

A watcher that finds a false checkpoint has time to have it stopped before anything that it proves
is paid. A withdrawal, a distribution claim or a MONKEY claim proven against a checkpoint pays only
once the checkpoint's challenge window has passed. The window is counted from the block time at
which the checkpoint was posted, and is 60 minutes at launch.

Before the window ends, the vault rejects such a payment with `ChallengeWindowOpen`, naming when the
window ends. The claim root that `MonkeyMinter` reads rejects the same way.

### The cap on young checkpoints

Withdrawals and distribution claims against checkpoints younger than a day count against one cap. At
launch, the cap is a tenth of the vault's USDC per rolling 24 hours.

The 24 hours are kept in hourly buckets, this hour's and the 24 before it. A payment therefore
counts for at least 24 hours. It leaves the cap as the 25th hour after the hour in which it was made
begins.

The cap is a share of what the vault would hold had nothing been paid against young checkpoints in
those 24 hours. That is its USDC now, plus those payments. It equals its USDC at the period's start,
except for two changes. What deposits brought in since raises the cap. What payments against older
checkpoints took out lowers it.

A payment past the cap reverts with `YoungCheckpointCapReached`, naming the time at which its
checkpoint is a day old. From then on, nothing caps what the checkpoint proves. A payment that the
vault's USDC cannot cover fails at its transfer, whatever the cap.

The window, the cap's share and the day are constructor values. The checkpoint store holds them to
limits, and nothing changes them after deployment:

- the window is from a second to 12 hours;
- the share is from one basis point to the whole;
- the day is longer than the window, and at most 7 days.

A checkpoint is settled once its window has passed and no challenge holds it or an earlier
checkpoint, as [Holds and availability challenges](#holds-and-availability-challenges) describes.
Only a settled checkpoint pays. The exit takes the latest settled checkpoint, so a root that someone
could still challenge is never the exit's.

The exit's period counts from the posting of the latest checkpoint whose window has passed, whether
or not a challenge holds it. A hold alone therefore never brings the exit closer.

The trading server signs each authorization once its checkpoint is final. Its payouts endpoint,
`/v1/accounts/{address}/payouts`, names, for each authorization, when its checkpoint's window ends,
and when the checkpoint is a day old.

Known limits:

- The window adds its length to every withdrawal and claim. During a daily turn of two or more
  members, it adds to the wait for [the log check](#the-log-check-before-withdrawals).
- A large honest withdrawal can wait a day, and a little more across a restart. Anyone with capital
  can fill the cap with withdrawals of their own against young checkpoints. Every other payment
  against a young checkpoint then waits until its checkpoint is a day old.
- An authorization lasts 24 hours from its signing, and the signing follows its checkpoint's
  finality by minutes. A payment past the cap therefore has only those minutes between its
  checkpoint becoming a day old and its authorization's expiry.
- Once the authorization expires, its account asks for it to be signed again. The new authorization
  proves against the same checkpoint, which by then is not capped.
- After a restart or a daily turn's handover, a reissue still proves against the checkpoint that its
  logged authorization named. The trading server rebuilds the proof from that authorization.
- When a logged proof does not verify, the trading server that starts proves the approval again at
  its newest checkpoint, which may be inside its window or young again. The Warning
  `payout_proof_unusable` is raised, and the payout reads `reproved`.
- With a day of at most 24 hours, a reissue's own 24 hours outlast its checkpoint's day, as the
  checkpoint was posted before the reissue was signed. The exception is when block time runs ahead
  of the trading server's time, which the store allows by up to its timestamp tolerance.
- An authorization whose `expires_at` falls before its `uncapped_from` is signed again once it
  expires, and then pays.
- A distribution claim past the cap pays at its rejection's `uncappedFrom`, with the proof that it
  was rejected with. The trading server serves a proof at the vault's newest checkpoint only, which
  a later request finds younger.
- The window protects only if a watcher's proof or challenge is included within it. Arbitrum's
  sequencer can leave a watcher's transaction out. Forced inclusion through Ethereum takes about a
  day, longer than the window, so Arbitrum's sequencer defeats the window if it censors watchers.
- Arbitrum's sequencer also sets the block times in which the window and the day are measured. It
  can set them up to an hour ahead of Ethereum's, and a day behind it. If Arbitrum's sequencer works
  with whoever posts a false checkpoint, it can therefore end the window before a watcher could act,
  with nobody censored.
- Censoring watchers for the day that forced inclusion takes ends the cap's day the same way, as
  does holding block time back and then moving it forward. After that the checkpoint pays uncapped.
  A longer day at deployment raises what that takes.
- The cap limits only what leaves before a checkpoint is a day old. A false checkpoint that survives
  its window and every challenge pays everything that it proves once it is a day old.
- The cap counts neither MONKEY minting, which the minter limits by the emissions released, nor the
  exit's payouts. The exit's payouts ignore withdrawal pauses by design.
- A proof that one epoch's signing key signed two conflicting artefacts strikes that epoch's
  checkpoints that are not settled, with every checkpoint posted after them. When the strike retires
  the current signing key, it also pauses withdrawals, distribution claims and claim roots, as
  [Fault proofs](#fault-proofs) describes.
- An availability challenge holds payments only while a range of a checkpoint's instructions is
  unpublished.
- The vault does not name the replay dispute game. No contract therefore holds a checkpoint's
  payments by itself when its state root disagrees with a replay of the true log. No two signed
  artefacts contradict such a root, so no fault proof can strike it.
- Within the window, only the guardian therefore stops a checkpoint with a false state root from
  paying, by its pause or by retiring the signing key. The guardian's pause stops withdrawals and
  distribution claims only.
- `MonkeyMinter` reads `claimRoot`, which the guardian's pause leaves open. Only retiring the
  signing key also stops MONKEY claims against a checkpoint with a false state root.
- A hold that ends in the checkpoint's favour before the checkpoint is a day old leaves its payments
  capped for the rest of that day. A hold that ends later releases everything the checkpoint proves
  at once.
- The holding cost of the [challenge bonds](#challenge-bonds) assumes a dispute ends within about a
  day. A dispute can end 21.5 to 23.5 hours after its checkpoint is posted. With a checkpoint young
  for 24 hours, that leaves half an hour to two and a half hours of capped payments.
- The time a checkpoint stays young may be set at deployment to up to 7 days, to outlast a longer
  dispute.

## Replay disputes

The replay dispute game runs a replay dispute on chain, as
[The replay dispute game](#the-replay-dispute-game) describes. The engine's code makes the checks
that one step of such a dispute needs, and each release builds a guest that proves one step.
A contract verifies the proof that decides a step, as
[The step proof's verifier](#the-step-proofs-verifier) describes.

A replay dispute settles a checkpoint whose root the published commands do not produce. The two
sides narrow their disagreement to one command, and then to one step inside that command. A
zero-knowledge proof then decides that step. This section describes what a step needs from the
state, and why a step proven from part of the state reaches the same result as the whole state.

Each command runs as a fixed sequence of steps. A step starts from a claim and ends at the next
claim. A claim is a state root together with the continuation, a hash of everything else that the
command has kept so far. A proof of one step cannot carry the whole state, so it carries a witness
instead. The witness is the part of the state that the step reads, together with a proof of each
part against the claim's root.

The state is held in a tree. Each leaf of the tree holds one entry of the state, such as an account,
a position or a market. The state root is a single hash of every leaf. A proof that a leaf is in the
tree, or that no leaf sits at a key, is therefore checked against the root alone.

A hash commits to the data that it covers, because any change to that data changes the hash. A claim
therefore commits to its state root and to everything else that the command has kept. The state root
commits to every leaf.

### The dispute's horizon

A command's trace is the sequence of steps it takes. Each round of a dispute splits a range of steps
16 ways, and eight rounds reach one step. A command's trace must therefore fit 2^32 steps. That
limit is the dispute's horizon.

The engine keeps the last 4,096 steps of the horizon for a command's end. A check in the engine,
called the guard, counts the steps a command takes. When a command reaches 2^32 less 4,096 steps,
the guard returns it to a restore point. A restore point holds the state root and the event stream
as they stood at that point.

Every command has a restore point at its start. Before its own work, a command catches up on the
rollovers, weekend closures and corporate actions that fell due since the command before it. That
work is its catch-up, and each of those events is a boundary. The trading server also sends a tick
on a timer, a command that moves the engine's time forward and catches up. A catch-up also has a
restore point at the start of each boundary after its first.

To defer a command, the engine stops its catch-up at a boundary, and the command does nothing more.
The next tick continues the catch-up from that boundary.

A deferred command first checks for close-out each account whose order filled in an earlier
boundary. A boundary's restore point therefore keeps 4,096 steps of room for each such account. The
engine keeps the point only where the steps taken so far leave that room below the guard's limit.
While that point is the latest one, the guard returns the command that much earlier.

A command that reaches the limit meets one of three outcomes:

- **Deferred.** When its catch-up kept a boundary's restore point, the command returns to the
  latest one, and the engine defers the command there.
- **Rejected, naming the first boundary.** When its catch-up kept no boundary's restore point, the
  rejection names the catch-up's first boundary in two cases:
  - the command reached the limit inside the first boundary;
  - the catch-up had begun a second boundary.

  The first boundary also covers the search for the next boundary and the writing of the first
  boundary's events to the event stream. No deferral can move a later command past the first
  boundary.
- **Rejected, naming no boundary.** Any other command is rejected without naming a boundary. That
  includes a command that reached the limit in its own work after a catch-up of one boundary, and a
  command with no catch-up.

A rejected command returns to its start, so it changes nothing but the sequence number it takes.

The trading server stops processing commands under Critical `trace_horizon_stalled` after a
rejection that names a boundary, and after any rejected tick. In both cases every later command
would meet the same work first. For any other rejection, it raises Critical `trace_horizon_refused`
and goes on.

After a stall, the trading server still seals and checkpoints the log it wrote, so a release that
raises the horizon can take it over. With rotation on, a stall passes from member to member, as
[Known limits of the published log](#known-limits-of-the-published-log) describes.

The trading server counts a command's steps in two cases. The first is when a bound from the
engine's full state could reach a sixteenth of the horizon. The second is when the bound could reach
the fewest steps at which the guard can return the command.

Where the bound keeps the guard from returning the command at all, the trading server counts the
steps as it applies the command, one step at a time. Otherwise it counts them first on a copy of the
engine. The bound therefore decides what a command costs to apply, and never its outcome.

The guard counts the steps into which the engine's code divides a command. A change to that division
therefore moves where a command near the horizon stops. Only a command under protocol `V120` or
later meets the guard.

### What a witness gives

Once the dispute has narrowed to one step, each side posts a list of the account addresses that the
step reads. A list also names any other key that the step reads at the head of a queue, such as the
next withdrawal request. The witness gives the state of the union of the two lists.

A list is honest when it names every address and key that the step reads. An entry is genuine when
the witness proves it against the claim's root, as present or as absent. Adding genuine addresses to
an honest list does not change the step's result. A side whose list is honest therefore needs
nothing from the other side.

Each side also states the claim at which it says the step ends. The side whose claim matches the
step's result wins.

For each address in the union, the witness gives the following:

- The address itself, its owner if it is a sub-account, and every sub-account of that owner. An
  account's volume tier and toxicity add-on are its owner's, so leaving out one member of a family
  would change what the others pay.
- Every leaf keyed by the address, each given or proven absent. These leaves hold the account, its
  request nonce, its emission and distribution entries, its stake and its session keys. They also
  hold its toxicity score, volume book, eligibility, reversed deposits, sub-account link, senior
  notes and count leaf.
- The account's positions, with each position's opening time and its take-profit and stop-loss
  levels, and its working orders and binary-option bets. The witness may give all of them or only
  part, as the next paragraphs describe.
- The account's pending markouts. A pending markout is a fill that waits to be measured against
  the index for the toxicity score. The account's count leaf records how many the account has. A
  witness that gives the account whole gives all of them. Otherwise it gives those that the step
  reads by their place in the queue and states how many it left out.

A witness that gives part of an account's positions, bets and orders states how many of each it
left out. The account leaf counts the account's positions and bets. The count leaf counts its bets
and orders. A count stated wrongly therefore does not match the root. The witness also names keys at
which it proves that the account holds no entry.

Several of a step's indexes come from the accounts given: a market's holders, a strike's holders,
and the indexes of levels and trailing stops. Such an index is complete for a market only when every
account given in part has its entries there given or proven absent.

Apart from the two reads below, a query is a read whose result depends on which accounts one of
these indexes holds at one market. Only a read in a step run from a witness can be a query. Before
each query, the step checks every account given in part. If the witness may have left out an entry
of any of them at the query's market, the step ends with no claim.

The two reads that are not queries make no such check. The first processes every account with a
position, in account order. It reads every market's holders, and also visits each account that has
positions the witness left out. The account's leaf counts its positions, so the step knows which
accounts those are.

Every market's holders and the accounts whose positions the witness left out are together every
account given that has a position. A read of only some markets' holders has no such guarantee, so it
is a query.

The second read that is not a query is a read of one account's own place in an index at a market. It
follows a read of that account's entry at the same market. The read of the entry ends the step if
the witness left the entry out.

At each market where a step queries one of these indexes, the honest witness gives every entry there
of each account given in part, or proves it absent. Here an entry is a position, a bet, an opening
time or a set of levels. For each account, the witness does the same at the market of each such
entry of that account that the step reads.

All four kinds go together because a bet would sit at a position's leaf in the same market, and a
position's opening time and levels sit beside it. At any other market, the witness leaves these
entries out. The witness's size then grows with what the step reads, not with every market that it
gives.

The step rejects a witness that gives a bet or a position in a market of the other kind. A walk of
a market's holders reads the market, so the witness gives it.

A step that reads an entry that the witness neither gives nor proves absent ends with no claim. So
does a step that reads all of an account's entries of one kind while some are left out, which
includes matching a fill against the account's pending markouts.

A step that reads a market's working orders while any account's orders are left out also ends with
no claim. Orders are keyed by their id and not by their market, so a witness cannot prove which of a
market's orders an account rests without giving all of them.

A witness also gives all of an account's orders when the step looks up, in that account's orders,
an id that another account holds. An order's leaf is keyed by its id alone, so the witness cannot
otherwise prove that the account holds no order with that id.

The witness also gives the leaf of the remaining state, which holds the state that no other leaf
holds. That leaf names every listed market and holds the size of each set that a step counts or
tests for emptiness.

The largest parts of the remaining state, and each market's pending listing notice, have leaves of
their own. The witness gives each of those parts only to a step that reads it, and proves each part
it gives against its leaf. An honest side gives each witness the parts that the unit read when the
side ran the command on its full state. A step that reads a part that the witness leaves out ends
with no claim.

The remaining-state leaf lists each underlying and each benchmark that holds such a part. A step
that goes through the underlyings or the benchmarks therefore finds every one, whether or not the
witness gives its part.

A market's bounds leaf holds `null` in place of its pending listing notice, so the leaf shows
whether the market has one. A step that goes through the notices therefore finds every one while
the witness gives every market's bounds. While the witness leaves out any market's bounds, such a
step ends with no claim.

The step writes each part that the witness gives into that part's leaf again, so no change to a
part escapes the state root. A listing notice is the exception. The step writes a notice's leaf
when it records a change to the market's bounds, and every change to a notice records one.

The witness gives the markets that the step reads, each with the history that sets its markout
spread. It also gives the market of each position and bet that it gives, since a step tells a
position from a bet by its market's listing. The remaining-state leaf names every other market, so
the step knows which markets the witness left out.

A step that reads a market left out or walks past one ends with no claim. So does a step that reads
every market while the witness leaves any out.

Every root also writes the senior notes' market leaf, marked at the value of a note. That value
depends on the house's net asset value (NAV), which depends on every market. The witness therefore
gives that leaf's mark, which the leaf's hash binds to the root.

A step reuses the mark if it leaves house cash, the house's unconfirmed deposits and the notes'
claims unchanged. The clients' unrealised profit or loss in every market given must also be
unchanged. While the notes have claims, any other step reads every market to mark the leaf again, so
its witness gives them all. With no claims, a note is worth par, and marking it reads no market.

The witness gives each market as the JSON that its leaf hashes. It also gives the lengths of the
listing and the quotes, which open that JSON. The step hashes the JSON, so the market it rebuilds
is the one the root commits. It decodes a market's listing and quotes only when the step reads
them.

A step that needs only part of a listing, such as its trading hours or its price rules, reads that
part from the JSON without decoding the rest. The step reads the part forward from the start of the
listing.

The read stops at the part the step needs. When the listing leaves that part out, the read stops at
the next part that the listing writes. When no later part follows, the read stops at the listing's
closing brace. The read reaches the closing brace only in a listing without sources. A listing
writes its sources last, so in any other listing the read stops at the sources at the latest. The
read never parses the listing's sources.

A witness gives the listing's length, which the leaf's hash does not fix. The step accepts a length
only where the text `,"quotes":` follows it. That text opens the market's quotes. It also appears in
a listing where a source maps a contract whose code is `quotes`, and in the quotes where a price
source is named `quotes`.

So the length can end the listing early, inside its sources. The JSON then ends with a contract's
symbol rather than a closing brace. The step reads no part forward from such JSON. It decodes the
whole listing instead, and ends with no claim.

The length can also end the listing late, inside the market's quotes. A part read forward is then
still the listing's own, because the read stops at or before the listing's own closing brace.

The step reads a binary option's terms from the end of the listing's JSON. It reads them only when
the given JSON is the listing alone. That JSON ends with a closing brace and does not continue into
the quotes. In any other case, the step decodes the whole listing.

So a witness that ends the listing late can give every part that a step reads forward, though the
whole listing would not decode at that length. A step that reads only parts forward gives the honest
claim from such a witness. A step that decodes the whole listing, or reads a binary option's terms,
ends with no claim. Such a witness therefore gives the honest claim or no claim, and never any other
claim.

The market's other fields follow the quotes, and the step decodes them at once. They must decode
as the market's own fields and nothing else, which fixes where the quotes end. A listing or quotes
taken at any other length is not valid JSON. A step that decodes one ends with no claim.

Some records of the operators, the votes and the binary markets have leaves of their own:

- the waiting elections, the rotation sets, the turn assignments and the rejected turns;
- each penalised member's fault record, and each account's time in office;
- the frozen binary models and the binary launch terms;
- the market bounds and the pending governance changes.

The witness gives every one of these records but the market bounds that the step does not read. A
market's bounds are its pending listing notice, its launch bands and its proposed listing. The
remaining-state leaf holds how many of these records there are, and they all count towards that one
number.

A market's pending listing notice has a leaf of its own, apart from the market's bounds leaf.
A witness that gives a market's bounds gives the notice only to a step that reads the notice. A
witness that leaves out a market's bounds leaves out the market's notice too.

The witness names each market whose bounds it leaves out, and its part of the state tree must hold
the leaf of that market's bounds. A witness that leaves out any other record therefore does not
match the root.

A step that reads or changes the bounds of a market that the witness left out ends with no claim.
So does a step that reads the bounds of every market while the witness leaves any out.

A step rejects a witness that gives two of these records under one key. The root covers only one
leaf at each key, but both records would count towards the number that the remaining-state leaf
commits to. The extra record could then take the place of a different record that the witness left
out.

Each market's leaf counts the accounts that hold a position in the market. For a binary strike, it
counts the accounts that hold the strike's contracts. A witness gives only the holders that the
lists name, so a step that needs a market's number of holders reads it from the market's leaf.

Every pending corporate action is in every witness. Each holder that an action captures has a leaf
of its own. The action's leaf counts them. A dividend pays its holders one at a time. A step that
removes an action also takes its holders one at a time. The witness gives the holder that each step
reads.

An action is removed once it applies. A dividend that fails is also removed. A split that fails
stays pending, and its holders keep their leaves. A step that reads all of an action's holders at
once rejects a witness that gives fewer holders than the action's leaf counts.

Besides the markets, account entries, market bounds and parts above, a witness may leave out three
more kinds of entry that a step does not read. The first is a market's trailing-stop peaks. A
trailing stop follows the best price that the market has reached since the stop was set. The peaks
hold those prices for the market's stops. The market's leaf still counts the stops that the peaks
cover.

The second is the pending markouts that the step does not read. The remaining-state leaf holds the
length of the queue of pending markouts. The witness gives each markout that it includes at its
place in a queue of that length, and nothing at the other places. Building the queue therefore
costs what the witness gives, however long the queue is.

The third concerns a command's touched accounts, the accounts that its fills touched. The claim
commits to them through a Merkle tree, as
[The checks after fills and the markout pass](#the-checks-after-fills-and-the-markout-pass)
describes. The witness leaves out the part of that tree that lies off the paths to the accounts
that the step reads.

A step ends with no claim in each of these cases:

- it reads an entry that the witness left out;
- it moves a markout that the witness left out;
- it searches the whole queue of pending markouts while the witness left any out.

The witness proves each part against the claim's root. It gives the part of the state tree on the
paths from the root to each key that the step reads or writes. It gives each subtree off those paths
in one of three forms:

- An empty subtree is given as empty.
- A subtree that holds two or more leaves is given by its two children's hashes.
- A subtree that holds a single leaf is given as that leaf.

When a step removes a leaf, the tree removes any branch left with a single leaf under it, and that
leaf moves up. The witness gives a single-leaf subtree as its leaf, so the step moves the leaf up as
the whole tree would. A leaf hashes differently from a branch, so a witness cannot give a single
leaf as a pair of children's hashes.

One kind of step proves its parts against another root. When the guard returns a command to a
restore point, that step runs on the state saved there. Its witness therefore proves each part
against the root saved with the restore point. The claim's continuation holds that root, so the
witness cannot choose it.

Two parts of a witness are proven against what the claim's continuation holds, not against the state
root. The first is the parts of the touched accounts' trees. Each is proven against its tree's root,
and a step that returns to a restore point uses the root kept there. The second is one account's
weight, which a step that allocates a reward period's MONKEY takes from its witness. The witness
proves it against the tree of weights that the continuation commits to.

Every entry that a witness gives must be covered by a leaf under the root. A position and a bet
share one kind of leaf, and the account leaf counts them together. A step therefore rejects a
position at a binary market or at the senior notes' market, and a bet at any other market.

A step also rejects levels or an opening time for a market in which the account holds no position.
It rejects levels in a form whose leaf would leave a field out or would hash the same as another
form, such as a trailing stop marked as guaranteed. It also rejects two entries that would write the
same leaf. Waiting elections must be in the order of their election periods, because their leaves do
not record their order.

### How each kind of leaf is read

A step can read leaves in five ways: by key, by visiting a set's members in order, by a set's size,
and at a set's first or last member. Every kind of leaf has one or more classes, and each class
allows some of these ways. The table below gives what each class requires of a witness. The step
checks each read that it makes against the classes of the kind of leaf that it reads.

The repository keeps a reference log for each protocol version, a fixed log that the tests replay to
its roots. A mass event is a command that acts on every holder of a market or on every account, such
as a weekend close-out or a dividend. One test runs every reference log and every mass event, and
fails on any read that the leaf's classes do not allow. A second test fails on any kind of leaf that
has no class.

A walk visits the members of a set one at a time, in the order of their keys. The walk's cursor is
the key of the last member that it visited, and the claim commits to the cursor.

The engine leaves one check out of its record of reads. An order of several legs checks the pending
markouts that its legs matched. Those markouts belong to the account that placed the order. The
step reads that account's whole list of pending markouts, so the witness gives all of them.

| Class | What the step requires | Kinds of leaf |
|---|---|---|
| Given whole | the leaf, or every member of the set | the remaining state, the exit terms, the custody state, pending corporate actions, and the operator, vote and binary records in leaves of their own, except the bounds of markets that the step does not read; the witness proves that the root holds the bounds leaf of each market it leaves out |
| Keyed by an address | every leaf keyed by each listed address and its family alone, given or proven absent. Of an account given in part, the witness gives the orders that the step reads, or all of them. At the market of each of the account's positions, bets, opening times and levels that the step reads, it gives all four kinds. It does the same for every account given in part at each market where the step queries an index built from the accounts given. The account's leaves count the positions, bets and orders left out | accounts and every entry keyed by an account |
| Keyed by a market | each market the step reads, or every market for a step that reads them all; the remaining-state leaf names the rest | markets, markout spreads |
| Looked up by key | each key the step reads, proven present or absent | credited and staking references, receipts and their transactions, legacy principal, approvals, corporate references, a market's trailing-stop peaks, a corporate action's captured holders as a capture writes them and a payment or removal takes them, the custody indexes' entries but the withdrawal tickets, the largest parts of the remaining state in `V123` and later, each market's pending listing notice in `V127` and later |
| Given whole by group | every member of each group the step reads, as many as the group's own leaf counts | a corporate action's captured holders, if a step reads them all at once |
| Walked | each member the step reads is one a list names | accounts, period results, stakes, note holdings, working orders and holders per market, holders per strike, the withdrawal queue's head, a corporate action's captured holders, pending and held deposits, the custody indexes' receipts, missing runs and recorded principals |
| Contiguous queue | the entries read at the queue's ends or by position | pending markouts, queued note redemptions, awards, the withdrawal queue's tickets |
| Emptiness by a committed count | the set's size, from the remaining-state leaf or a market's leaf | every set a step counts or tests for emptiness |
| Scan | every member | receipts, which the activations of V26 and V77 and the recording of the input counters scan, and staking references, which the activation of V27 scans |

The exit terms are a single leaf, which contains every figure that the section on
[the exit terms](#the-exit-terms) lists.

### Why a superset gives the same result

A genuine superset of what a step reads is a larger set of genuine entries, which includes every
member of each family that the superset touches. A step proven from the union of the lists is
correct when every genuine superset gives the same result as what the step reads. The argument
differs by the kind of step.

Three kinds of step read no state except what the check of the claim's continuation reads. They are
reading the command, streaming its events and halting. The honest list names whatever that check
reads. Each other kind of step has a subsection below.

#### A command's own work

This kind covers placing or cancelling an order, an operator instruction and every other command
that changes no custody state, apart from the walks that the subsections below describe. It also
covers two parts of a command that run as one step:

- the session refresh, which brings each market's trading session up to the command's timestamp;
- the rollovers of a log under protocol versions up to V22.

The step selects the accounts it acts on from indexes that it rebuilds from the accounts the witness
gives. For example, it selects the working orders that a price triggers, the levels that the price
fires and the accounts below their close-out level. Each of these tests depends only on the
account's own entries, its family's entries and the market's state.

An account that the honest list leaves out is therefore one that the test does not select. Adding
that account to the witness leaves it unselected. The honest list names every account that the step
reads by address, and every member of each set that the step reads whole.

A few of these steps test an index for emptiness or size without acting on its members. Whether a
market holds positions decides how an operator may change the market's price rules, benchmark,
calendar, futures contracts or quote currency. That test reads the count in the market's leaf.

Before a price command fires a market's take-profit and stop-loss levels, it brings the market's
stress level up to date. It does so only if some account holds levels in the market. The step tests
this by reading the account that comes first in the market's index of level holders. The honest list
therefore names that account, so the index that the union rebuilds holds at least one holder.

#### Prices, fills and close-outs

A price command walks the guaranteed stops, working orders and take-profit and stop-loss levels that
the price reaches. It then walks the accounts below their close-out level. Each step of a walk takes
the next member after the walk's cursor. It finds that member in an index that the step rebuilds
from the accounts that the witness gives.

Whether an account is a member depends only on its own entries, its family's entries and the
market's state. The argument for closing a staking period, below, therefore applies. A close-out
check visits every holder of the market, and tests one account per step. Its order therefore does
not depend on the index of close-out levels that the engine keeps when it applies a command whole.

Within one account's close-out, each step closes one position or offset group, or sells back one
bet. The step reads no other account. A fill that matches earlier fills of its account for the
toxicity score takes one of the account's pending markouts per step, and the witness gives all of
them.

An order of several legs keeps what its legs change in the claim until every leg has filled. It then
writes those changes to the state, one part per step.

#### The corporate timeline and the rollovers

The timeline looks for the next date on which a corporate action or a rollover falls due. Each of
its steps reads the next pending action, in the order of their identifiers. It also reads the first
action that it has found due, to check that date. Every pending action is in every witness, so the
next action is the same. At that date, each step takes one action that falls due there.

A capture records one holder's quantity per step. It takes the holders from an index that the step
rebuilds from the accounts that the witness gives, as a close-out check does. It reads how many
holders the market has from the market's leaf.

A dividend checks every holder's payment and the running total before it pays anyone. It checks one
holder per step, and then pays one holder per step.

A split checks every holder, every owner of a working order and every pending markout before it
changes anything. It checks one of them per step. It then scales the holders' positions, the working
orders and the pending markouts, one per step. It reads each markout by its place in the queue, so
the witness gives that markout.

A dividend's checks take the next holder after the cursor that the claim records. Its payments take
the first holder left, because each holder is removed as it is taken. The removal of an action's
holders also takes the first holder left. The honest list names that holder.

Every holder that the witness gives is proven present, so the union yields the same holder. When no
holder is left, the honest list names none, and no genuine holder remains.

The close-outs at the start of a weekend gap test one account per step, as a close-out check does. A
rollover charges one account per step. The claim keeps the roots of the complete subtrees over the
charges so far. Each charge extends them, and the last charge gives the root over all of them.

#### The checks after fills and the markout pass

The accounts that a command's fills touched are its touched accounts. The claim commits to them
through a Merkle tree over them. Each account's key in the tree is its address, so the keys run in
account order. The claim holds the tree's root and the number of accounts, and so stays the same
size however many accounts the fills touch. While a check runs, the claim commits to the accounts it
checks in the same way.

A fill adds its account to the tree, unless the tree already holds it. The witness gives the part of
the tree on the path to that account, which shows whether the tree holds it. Each step of a check
takes one account, the next after the last one it took. The witness gives the part of the tree on
the paths to both accounts, which shows that no account lies between them. The first step takes the
account with the lowest address, and its path shows that no account comes before it.

The step checks each part against the root in the claim. The step then reads the account by
address, and checks whether that account is below its close-out level. A step that reads an account
that a part leaves out ends without a result.

The markout pass takes one markout per step from the head of the queue. It returns those that must
still wait, one per step. The queue runs without a gap, so the step reads it at its ends or by
position, and needs no list.

#### Weighing accounts at a reward period's close

A command that closes a MONKEY reward period first weighs each account that has a period result. An
account's period result holds its realised results and write-offs over the reward period, from which
the engine computes the account's weight. Each step weighs the account with the least address that
still has a period result. An account with a positive weight joins the end of the list of weights
that the allocation reads.

The honest list names that account. For each listed address below it, the witness proves that the
address has no period result. The union therefore yields the same account. The number of accounts
left comes from the committed size.

#### Allocating a reward period's MONKEY

The command then allocates the reward period's MONKEY to the weighed accounts by their weights. The
weighed accounts and their weights form a list, in account order. The claim commits to the list by
a Merkle tree over it. The claim's continuation holds the number of entries and, for each level of
the tree up to the highest it fills, the root of one complete subtree. That is at most 32 hashes.

Each step takes one account at its place in the list. The witness gives that account's weight with
the hashes beside its path to the tree's root. The step checks the path before it reads the account
by address. No other account is read.

#### The stress refresh

The stress refresh brings each market's stress level up to date. Each step refreshes one market.
The stress refresh reads every market, so its witness gives them all. The next market is therefore
the same.

#### Withdrawal approvals

Each step takes the request at the head of the withdrawal queue. The honest list names that
request's key. For each listed key below it, the witness proves that no request exists. The union
therefore yields the same request. The step reads the request's account by address.

#### Custody instructions

Under protocol version V119 and later, the state root commits the custody indexes. The indexes hold
these entries:

- each live receipt above the finalised frontier;
- the live receipts at each vault deposit id;
- the receipts that are still pending;
- each transaction's terminal hold, and its count of legacy credits;
- each run of vault deposit ids that no live receipt holds, called a missing run;
- the principal recorded at each such id;
- each queued withdrawal's ticket, and the ticket at the queue's head.

A custody instruction reads each entry by its key, or finds one with a search over a range of keys.
The frontier count is the deposit count at the finalised frontier. A frontier's advance takes the
live receipt in the lowest block, one receipt per step. It then forgets each missing run and
recorded principal below its new frontier count.

The exit terms' refresh seeks the missing runs and recorded principals from the frontier count. It
also seeks the highest vault deposit id that a live receipt holds. A reorganisation reads each
move's receipts by key, and seeks the missing run before an id.

Each search takes the least or the greatest entry in its range, and the step records the entry that
it finds. The honest list names that entry's key. Every entry that the witness gives is proven
present, so none lies nearer than the true entry. The union therefore finds the same entry. When the
search finds none, no genuine entry lies in the range.

The root commits no count of a custody index's entries, so no witness can show it gives every
entry. No custody instruction reads a whole index. The step rejects a read of every entry of an
index once the read covers an entry that the witness gives.

Recording the input counters reads every receipt above the finalised frontier. The step then
requires the witness to give every receipt, against the count that the remaining-state leaf commits.

A credit's repayment walks the deposits kept against its account, which the account's
reversed-deposit leaf counts. The witness gives all of them once the step reads the account.

The exit terms hold the total principal of the pending deposits and of the held deposits. A witness
need give only the deposits that the step reads, so the step cannot add these totals up again. The
witness gives the exit terms that the claim's root holds, and the step checks them against their
leaf.

For each pending or held deposit that the step wrote, it adds the new principal and takes away the
old one. The step wrote each such deposit by its key, so the witness proves the old one present or
absent. The deposit cursor, the listed missing ids, the unlisted principal and the receipt principal
come from the custody state. The frontier count comes from the remaining state. Every witness gives
both whole.

A pending or held deposit's leaf depends on whether its receipt is recorded. For each such deposit
that the step changed, the step requires the witness to prove the receipt present or absent. In
protocol version V125 and later, a root also writes the held and pending deposit leaves at each
changed receipt's reference again. The step requires the witness to prove each of those deposits
present or absent.

The step rejects a read of a held deposit, or of a queued withdrawal, whose leaf the witness gives
as the other kind's entry. A read of a held deposit is also decided by the deposit's record leaf.

#### Note payments

Each step takes the redemption at the head of the senior notes' queue. Each queued redemption has a
ticket number, and the engine records the ticket that the next redemption will take. The queue is
paid only from its head, so its tickets run without a gap up to the one before that next ticket. The
remaining-state leaf commits to the queue's size.

The head's ticket is therefore the next ticket less the queue's size. The step reads the head by its
ticket, and needs no list. It reads the holder's account by address.

#### Closing a staking period and accruing the coupon

Each of these walks takes the next account after a cursor that the claim commits to. The step reads
that account by address, and the honest list names it.

Closing a staking period first walks every account. That walk adds up what the house would bear if
every deposit that is not yet final were reversed. Closing the period distributes none of that
amount. Closing the period then walks the stakers.

Accruing the coupon walks the holders of senior notes. It runs when a staking period ends, and
before a vote's change of the notes' terms takes effect.

Every member that the witness gives is proven present, so none of them lies between the cursor and
the true next member. The union therefore yields the same member. When no member is left, no genuine
member lies after the cursor. The totals that a walk adds up are part of the claim.

Closing a staking period pays the awards before the stakers. Each step reads one award by its id.
The award ids run from 0 without a gap. The remaining-state leaf commits to how many awards there
are. The step therefore needs no list of award ids.

A step that pays an award credits the recipient's distribution, which it reads by address. The
honest list for that step names the recipient.

#### Approving an award

Each award names a published security advisory by its identifier. An advisory can be awarded only
once. A vote that approves an award first compares its advisory with the advisory of each earlier
award. Each step compares one earlier award, which it reads by its id. The engine rejects the
approval when the advisories match. As when a staking period closes, the committed count of awards
means that the step needs no list of award ids.

#### Binary settlement

The step rebuilds an index of each strike's holders from the accounts that the witness gives. The
claim commits to the settlement's cursor. Each step pays the strike's next holder after the cursor
in the rebuilt index. The argument for closing a staking period therefore applies.

The market's leaf counts the strike's holders. From that count, the step reports how many holders of
the strike it leaves unpaid. It keeps the strike listed until none is left. Later steps settle the
debts of the holders paid, from a list that the claim commits to.

A holder that is paid may still owe a debt and hold no position. For each such holder, the engine
tries to sell back each of the holder's other bets, one bet a step. Each bet is the holder's own
entry, which the witness gives in full. Once the holder holds no bet, a last step writes off what
the holder still owes.

A bet that cannot be sold, such as one past its cut-off, waits for its strike to settle. A winning
bet pays its payout, and a bet whose expiry is void refunds what the holder paid. Either amount
reduces the debt before the holder keeps any of it. A losing bet pays nothing.

#### Splitting corporate snapshots

An activation can find holders captured into an action's own leaf. It moves each holder into a leaf
of its own, one holder per step. It takes the actions in the order of their identifiers, and each
action's holders in the order of their addresses. The action's leaf holds the holders still to move.
Every witness gives every pending action, so such a step reads nothing that a list must name.

### The step's proof

A zero-knowledge proof of one step is made by SP1 6.10, a zero-knowledge virtual machine, on CPUs.
The program it runs is the guest. Each release builds its guest from its own source, with the same
`engine-core` code that the trading server runs. The release's manifest pins the guest's program
hash, and the timelock records that hash for the release in the operator registry's
`ReleasePrograms` contract. A recorded program hash never changes.

Each checkpoint names the release that made it, so a dispute game selects the guest by that release.
A checkpoint made before an upgrade that keeps the signing key proves under the earlier release's
guest. A checkpoint made after it proves under the later release's guest.

The guest reads the step's witness, the disputed command and each side's list as that side posted
it. It runs the step and commits a statement, which a proof makes public. The statement names the
following:

- the chain, the vault and the dispute game;
- the release that the checkpoint names, and the step's index in the command's trace;
- the commitment to the command's input;
- the claims before and after the step, and the command's digest when the step ends the command;
- the hash of the defending side's list and of the challenger's, each as posted, and each list's
  weight once closed over families;
- whether the command's bytes are malformed.

The command's bytes must hash to the input commitment that the claim before the step holds, or the
guest refuses. Bytes that hash to it but are not the command's canonical encoding, at the claim's
sequence number and timestamp, are malformed. So is a command that the state before it cannot take
at that sequence number and timestamp. The statement then says so, with no claim after the step,
so the side that posted the commitment loses.

The guest states a command malformed only over the claim's own state: one that proves against the claim's
root and that its own code can read and the step takes. Over any other state it refuses.

A command that names a protocol version newer than the guest's own code knows, an activation's target
included, is malformed as well. An honest release never signs a checkpoint over such a command, because it read every command that the
checkpoint covers. If a dishonest signer does, a proof of the statement is a loss for the side that posted the
commitment, so the dispute does not time out.

The guest checks that the step's index is the number of steps that the claim before it counts.
After the command ends, the index may be larger, because each further step changes nothing.

A list that does not decode lists nothing. Of the keys a list names, the guest keeps only those an
honest list names. These are the members of a walked collection that are not an account's entries,
and whose entry no other collection shares. A list names an account by its address. Whatever bytes
a side posts as its list, the guest still produces a statement, and the statement holds the hash of those bytes.

The guest refuses a state that names a protocol version newer than its own code knows. A release
therefore never proves a state that only a later release can produce.

### The step proof's verifier

The contract `Sp1StepVerifier` runs on Arbitrum. It checks the compressed proof that decides a step,
which [The step's proof](#the-steps-proof) describes. The verifier checks it directly, with no
pairing-based wrapper, so the check needs no trusted setup.

The check of the proof that the verifier's tests use costs about 1.3 billion gas, and an Arbitrum
transaction may use at most 32 million. The check therefore runs as a session of many transactions,
which anyone may send. The tests' proof takes 69 of them. Seven carry the transcript, and 62 check
two queries each, which makes 124 queries. A larger trace's proof costs more, and the number of
transactions depends on how its sender groups the proof's parts.

A session opens only for a program that the `ReleasePrograms` contract records for the step's
release. It verifies only a proof that commits the step's statement, which the guest commits. The
`verified` function answers true only to the contract that opened a session. The outcome itself is
public, in the `sessions` getter and the `Verified` event.

Each transaction continues the check from a state that the session has reached, and gives the next
state. The session keeps a hash of each state that it has reached. A run is a sequence of
transactions from the session's start, each continuing from the state that the one before it gave.
A transaction that starts a false run leaves a true run able to go on. The session is verified once
one run passes every check.

The verifier has these limits:

- It is as sound as SP1's proof system at the parameters that SP1 sets for compressed proofs.
  It uses 124 queries, with proofs of work.
- It is a port of SP1's own verifier. Its tests hold it to SP1's code, and the README of
  [`contracts/sp1-vectors`](../contracts/sp1-vectors/README.md) lists each place where it departs
  from that code. No third party has audited it.
- A session that nobody completes stays open. The dispute decides what an unfinished session means.

### Tests

Tests check the property by running steps from witnesses beside the whole engine. Each step must
reach the claim that the whole state reaches. The tests run every step of the latest reference log,
and every step of each mass event's own commands on a book of 100 accounts. They also run an
operator's change to a market whose holders no list names. They also run every step of commands
that reach a small horizon, including each step back to a restore point.

Under protocol version V119 and later, the tests run every step of custody instructions. These are
credits, a reversal, a replacement, a frontier's advance, a reorganisation and a repayment of a
write-off. They also include pending deposits with their screening retries, and credits that adopt
legacy credits.

Every step of every reference log of protocol version V116 and later also runs through the guest's
own input, natively. In each one, the statement must reach the claim that the whole log reaches.

Further tests pad the lists with genuine accounts below and above the true members, with addresses
that hold no account, and with whole families. Others forge one part of an honest witness at a time,
such as a leaf, a balance, a committed size, the exit terms or an entry that no leaf covers. The step
must reject each forgery with the error that names it.

Other witnesses leave out a receipt, a pending or held deposit, a legacy credit or an entry of the
custody indexes that the honest witness gives. The step must reject each, or reach the same claim.

### Known limits

- The vault does not name the replay dispute game when it is deployed, so no dispute runs this step
  on chain. The engine's code, `engine replay --micro-steps --witness` and the guest run the step and
  its checks.
- A compressed proof of one step needs about 28 GiB of memory, with one prover worker of each kind.
- The release that a checkpoint names is stored as signed. The replay dispute game judges a
  checkpoint under the program of the release the vault named current when it was posted, not the
  one it names. A checkpoint posted under a release with no recorded program, or a release whose
  guest refuses its state, cannot be proven.
- The superset property is a property of the engine's code, not of the root. The tests above check
  it for every kind of step, but they cannot cover every state.
- Under protocol versions up to V118, the exit terms at every root read every receipt above the
  finalised frontier. A step there that changes custody state or the finalised frontier is
  rejected. A step that only moves the withdrawal queue is not rejected.
- The root commits no count of a custody index's entries. A step that reads every entry of an index
  is rejected once the read covers an entry that the witness gives. An instruction that needs such a
  read needs a committed count first.
- A step of a command under protocol versions up to V115 is rejected, because the root that it
  starts from commits to no count. A dispute over a command in that part of a log cannot be settled
  from a witness.
- The activation of V116 writes each account's first count leaf, in a separate step for each
  account. Each of those steps is rejected, because the root that it starts from commits to no count
  of the account's working orders and pending markouts. No witness can therefore show that it gives
  all of them.
- A log whose genesis activates V116 writes no count leaf in a separate step, because no account
  exists at genesis.
- An activation that takes a log at V113 or an earlier version to V114 or later first moves records
  into leaves of their own. It moves each record in a separate step, and each of those steps is
  rejected too.
- The activation of V119 starts the committed custody indexes in a separate step. It then builds
  them from every receipt, in a separate step for each receipt. It then lists the exit terms'
  missing ids, in a separate step for each id. Each of those steps is rejected too.
- A step may read an entry that the witness left out. The step then ends without a result,
  instead of returning an error. Either way, no proof can be made from that witness. The entries
  that end a step in this way are:
  - a market, or a market's bounds;
  - an account's position, bet, order, opening time or levels;
  - a trailing-stop peak;
  - a pending markout;
  - an account that a command's fills touched;
  - a part of the state that has a leaf of its own.

## Holds and availability challenges

The vault's checkpoints commit to the trading server's log, but the log itself lives off chain, in
the archive and on the trading servers. Anyone who cannot get part of the log that a checkpoint
commits to can challenge it on chain. The trading server must then publish exactly that part on
chain before a deadline, or the checkpoint is struck.

**Holds.** A challenge holds the checkpoint it names and every later checkpoint. The vault's dispute
contracts place holds through `CheckpointHolds`, the vault's record of open holds, which has no
owner. A dispute contract can hold only a checkpoint inside its challenge window.

A hold lasts until the dispute contract that placed it releases it, however long its challenge takes
to end, and releasing one hold releases no other. A checkpoint is settled once its window has passed
and no hold covers it, that is, no hold is on it or on an earlier checkpoint.

The vault pays a withdrawal, a distribution claim or a MONKEY claim only against a settled
checkpoint. It refuses one inside its window with `ChallengeWindowOpen`, and a held one with
`CheckpointHeld`. Earlier checkpoints stay payable while a later one is held.

A strike refuses only checkpoints that are not settled, so it never moves back past a checkpoint a
payment was proven against. The pause a strike starts lifts only once a checkpoint of a later epoch
is settled.

**The challenge.** A checkpoint's prefix points split the instructions it covers into ranges. A
point falls after every 1,000th instruction or 1 MiB of log entries, and at every checkpoint entry
in the log, whether or not the vault took it. The first point is the parent checkpoint's and the
last is the checkpoint's own. Each checkpoint signs a root over its points.

A challenge names a checkpoint the vault holds inside its window, and one range by its index among
those points. Anyone may open one through the `Availability` contract by posting the availability
bond, $5,000 at launch, through the bond escrow [Challenge bonds](#challenge-bonds) describes. Only
one challenge of a range is open at a time. A range once published is never challenged again.

**The answer.** Anyone answers a challenge by publishing its range. First come the range's two end
points with their Merkle paths against the checkpoint's points root. Beside them come the paths of
the root's first point, which must be the parent checkpoint's, and its last, which must be the
checkpoint's own sequence number and prefix. So no set of points but the checkpoint's own answers.
An index past the last range names the last range.

Then come the range's log entries, in as many transactions as it takes. Each entry is published as
the exact bytes the log's command digest hashes, an instruction with its events and its seal. The
contract rehashes each entry with Arbitrum's SHA-256 precompile and extends the cumulative prefix
from the range's first point. It hashes an entry sealed in the current format in 64 KiB chunks, and
an older entry whole.

Each publisher builds a publication of its own, so a publisher that sends other bytes stops no one
else. A publication stands when the prefix at the range's last instruction equals the committed one.
A range of 1,000 instructions of 800 bytes took 10 transactions and 16.6 million gas on Arbitrum
Sepolia. A 1 MiB range took 12 transactions and 20.8 million gas. That was under a dollar a range at
Arbitrum One's prices of December 2026. The deadline is 2 hours from the challenge at launch.

The trading server in office answers a challenge of its own checkpoint at once. It publishes from a
relayer account of its own through its checkpoint endpoint, and never while a call it sent earlier
may still land. A call sent before a restart can still land late, and leave the publication where
its log cannot go on. The trading server then fills the publication out to its end, which the
contract discards, and publishes again.

Any copy of the log answers too. A rotation-set member answers from its copy between its turns, and
so does a standby. The log watcher, `engine watch`, answers from its copy when its config names a
responder account. An outage of one trading server therefore does not strike a checkpoint while
another copy answers by the deadline.

A copy answers only once a third of the deadline has passed, 40 minutes at launch. It publishes only
while the challenge is still open, and it reads the challenge again before each call. So it stops
once another publisher's range stands, and in the usual case only the trading server in office pays
for the range.

Each process that answers must publish from a relayer of its own, on a publication of its own. Two
publishers on two relayers never get in each other's way. Nothing checks that two processes use
different relayers. Two processes that shared one would move each other's publication, so neither
might finish in time.

The forfeited bond pays only the publication that stands. A copy whose publication does not stand
therefore pays its own gas for what it sent. That is about $0.60 for a 1 MiB range at Arbitrum One's
prices of December 2026, and more for a larger range.

Each responder raises Warning `availability_challenged` for every open challenge. It raises Critical
`availability_unanswered` once half the deadline has passed, unless its log holds no entry at the
checkpoint's sequence number or holds it with another points root. Both alerts say whether the
responder is the trading server in office or a copy. A copy that publishes raises Warning
`availability_published_from_copy`, since the trading server in office did not answer in time.

**The outcome.**

- A publication that stands before the deadline ends the hold and records the range as published.
  The forfeited bond pays the publisher its gas, 64 USDC base units per byte of its calls' encodings
  at launch, about $67 a mebibyte. Bytes a call carries past its encoding count for nothing. The
  rest goes to the member of the rotation set the checkpoint names, or to the publisher when it
  names none.
- A challenge whose index, past the last range, names a range published already or named by another
  open challenge is lost at once. It pays out the same way, the bounding call counted as a
  publication.
- If no publication stands by the deadline, anyone can strike the checkpoint. The strike refuses the
  held checkpoint, every later checkpoint and its epoch's other checkpoints that are not settled. It
  retires the signing key, pauses payments and promotes the next member, as
  [Fault proofs](#fault-proofs) describes. The challenger's bond is returned.
- The strike also slashes the named member's whole self-bond. Half of the slashed bond is burned,
  and the challenger is paid the rest.
- A publication that stands with an entry whose framing fails strikes the checkpoint at once, with
  the same outcome.
- If another dispute strikes the challenged checkpoint first, the challenge closes. Anyone can close
  it, and an answer or a strike that comes later closes it too. Closing releases its hold and
  returns its bond.

A range published on chain that matches the commitment is the log's canonical copy of those
instructions. The log watcher, `engine watch`, reads each published range back from its
transactions. After three failed polls it pages, tries at longer spaces, and lets the range go
unread once its checkpoint is settled. It keeps each range it reads back with the checkpoint it was
published for.

The watcher then refuses an instruction from the stream or the archive that differs from the
published one at its sequence number. Once the vault no longer holds that checkpoint, the range
binds nothing and the watcher drops it. A publication that stands but holds an entry that is not an
instruction pages Critical `watch_published_unparsable`. `engine replay --published` holds a log to
the ranges a watcher kept.

A watcher's copy can stop short of a checkpoint whose instructions neither the stream nor the
archive serves. Once the watcher finds that the operator has stopped serving them, it takes them
from the range published on chain. When the copy already holds the range's first instructions, it
takes the remaining ones.

Each instruction must extend the copy's chain of seals. A checkpoint entry restarts that chain. The
operator's log can hold a checkpoint entry that the copy lacks at either edge of the range: just
before the range's first instruction, or right after its last. The instruction after that edge then
chains from the checkpoint entry. The watcher accepts that link only for the state root that its own
replay reached there.

A gap is a span of the copy that holds the instructions of a published range and nothing else. Each
instruction keeps its enclave seal. The ML-DSA seal entries, MACs, signer entries, signed
withdrawals and checkpoint entries between the instructions are missing, and nothing is made up for
them. The watcher records the sequence numbers of each gap in `gaps.json`, beside its copy. Each
time the watcher starts, it reads `gaps.json` and replays each recorded span as a gap.

`engine replay` takes the same instructions where the log that it reads lacks them. The log may lack
a whole segment that its manifest still lists.

Replay reads the instructions from a watcher's kept ranges with `--published`. With
`--custody-config`, it reads them from chain alone, from the `Availability` contract that the
config's `[availability]` section names. It takes only the ranges whose checkpoint the vault still
holds.

Replay prints each gap. A log that lacks instructions that no range holds is rejected.

The instruction after either edge of a gap can prove that a checkpoint entry stood at that edge. The
gap's line then names the checkpoint. The replay treats the missing entry as that checkpoint in
every respect but the entry's own fields. A later checkpoint may name it as its parent. A payment
may be signed against it.

With `--custody-config`, the vault's record of the checkpoint stands in for the entry. The replay's
root there must match that record. So must its cumulative command prefix, inputs digest and
timestamp, where the checkpoint store keeps them. This holds for every such checkpoint up to the
vault's finalized one, and for a vault anchor where a gap ends the log.

The replay rejects a log that lacks a checkpoint the vault holds, unless a gap's edge proves it. The
vault anchor is the one exception.

The watcher challenges a range that neither the operator's stream nor the archive has served in
time. It challenges only a checkpoint that its missing-log check finds its copy lacks. The check
finds a copy that has stopped short of the checkpoint. It also finds a copy that receives the
checkpoint's instructions too slowly to hold them before a set time.

Before it challenges, the watcher waits a grace, 5 minutes at launch. The grace counts from the
checkpoint's posting, and from the poll that first found its copy short. The grace ends no later
than 3 minutes and two poll intervals before the challenge window closes.

The set time comes before the challenge window closes by that grace, two poll intervals and 3
minutes. At launch, with 5-second polls, that is 8 minutes and 10 seconds. Once the set time has
passed, a copy that has not reached the checkpoint is found short at once, however fast it moves.

Without this check, an operator could stream its log one instruction at a time. The copy would then
move at every poll, but never reach the checkpoint.

The watcher counts the range as the trading server places the points, from the parent the vault
records. It never challenges a range its copy holds.

When it cannot tell whether a point falls at its copy's last instruction, it names the next range,
which its copy lacks too. Once that challenge is answered, it challenges the range before it, which
holds the end of what its copy lacks.

It opens one challenge at a time, when most of its custody providers find the call succeeds, at the
nonce a majority of them report. The challenge's maximum bond is the current bond, as most of the
providers report it. The watcher counts a challenge as opened only once a majority shows it open.
It strikes its challenge once the deadline passes unanswered, and closes it once another dispute
strikes the checkpoint.

After one of its challenges is answered, the watcher challenges nothing more until its copy moves,
unless its copy already holds the answered range. The watcher reads every challenge on chain before
it challenges again, so a restart keeps this stop and the follow-up of an uncertain challenge.

Known limits:

- The contract checks only each entry's framing. An entry must open as the instruction at its
  sequence number, `{"seq":<sequence number>,"ts":`, and close its object. An entry that is well
  framed but does not parse as an instruction passes this check. Such an entry is left to whoever
  replays the published range.
- Another challenge can be lost just before the watcher's challenge lands, which raises the bond
  above the watcher's maximum. The chain then rejects the watcher's challenge, and the rejection
  costs the watcher only the gas of the transactions that it sent. At a later poll, the watcher
  reads the raised bond and challenges again with that bond as its maximum.
- A member and a challenger acting together can raise the availability bond's multiplier at the cost
  of gas only, up to its cap of eight times the base bond. The challenger's lost bond goes back to
  the member, less the publisher's gas. A watcher should therefore hold the capped bond, $40,000 at
  launch.
- A member that will not publish can challenge its own ranges first, from another address. Only one
  challenge of a range is open at a time, so no watcher can challenge them. The strike at the
  deadline then slashes the member's self-bond and burns half of it. The member's own address is
  paid the other half, and no watcher is paid. The member loses half its bond for certain, and its
  qualification until it bonds again.
- Inside a gap, each instruction is checked by its enclave seal, and the checkpoints after the gap
  commit to all of them. The ML-DSA seals and MACs that the gap lacks cannot be checked. The next
  ML-DSA seal after the gap still covers every instruction before it.
- A withdrawal that an instruction in a gap approves has no signed entry in the gap. Its payment can
  still be signed later in the log.
- `engine replay --published` does not check a watcher's kept ranges against the chain. The seals
  and later checkpoints check their instructions. A gap at the end of the log has no later
  checkpoint, so only its seals check it, as they check the log's own instructions after its last
  checkpoint. `--custody-config` reads the ranges from chain instead.
- A replay names a checkpoint entry that a gap lacks in two places only. One is where the next
  instruction's seal proves the entry. The other is the vault anchor, where a gap ends the log.
- With `--custody-config`, a replay holds each checkpoint that it names this way to the vault's
  record, up to the vault's finalized checkpoint.
- A range that the chain holds but that cannot be read back, as one published through another
  contract, fills nothing. A replay that needs its instructions is rejected.
- Only a watcher's copy takes a gap. A member's copy can hand over keys, upload the archive and be
  promoted, so it still waits for the operator's own entries.
- The watcher reads at most 64 MiB of a publication's logs and calls from each provider, for at
  most a minute. A range whose publication takes more is not read back, and the watcher pages
  `watch_published_unread` until the range's checkpoint is settled. Nothing bounds the events of the
  instruction that ends a range, so a valid range can pass this limit.
- The watcher reads a publication back from each transaction's own input. A publication sent through
  another contract, such as a wallet contract or a batch of calls, stands on chain but cannot be
  read back this way. The watcher then pages `watch_published_unread` until the range's checkpoint
  is settled.
- The watcher names a range by its index among the points the trading server places. A signer that
  commits points of another shape, with the right first and last points, can make that index name a
  range the watcher's copy holds. The watcher then loses its bond and challenges that checkpoint no
  further.
- A hold is kept by sequence number. A challenge whose checkpoint another dispute struck keeps
  covering whatever the vault posts at that sequence number and after, until it closes. Until then,
  payments against those checkpoints wait.
- While the vault's first checkpoint is held, no checkpoint is settled. An exit that starts then
  takes no root, and every deposit is refunded.
- A vault deployed without holds settles every checkpoint whose window has passed, and the
  `Availability` contract refuses to deploy against it.
- The deadline protects only if the publication's transactions are included. Arbitrum's sequencer
  can leave them out, as it can a watcher's challenge, and a range whose publication cannot finish
  by the deadline is struck.
- The gas rate pays publication by the byte. It covers about 100 times the measured cost at December
  2026's prices. It does not track the price of gas, and pays nothing beyond the forfeited bond.

## Price challenges

A logged venue price can be challenged on chain. MONKEY stakers decide the challenge by a vote, each
judging from the venue's own published history. A price challenge settles prices only. A false state
root is a [replay dispute](#replay-disputes).

**The challenge.** Anyone may challenge one quote of a price instruction through the `PriceVote`
contract. The challenger posts the price bond through the bond escrow that
[Challenge bonds](#challenge-bonds) describes. At launch the bond is $25,000. The challenge names:

- a checkpoint the vault holds inside its challenge window;
- the instruction's sequence number, which must lie after the checkpoint's parent and no later than
  the checkpoint itself;
- the market, the source, the logged mid and time, and for a futures market the contract.

The challenge holds the checkpoint and every later one, as
[Holds and availability challenges](#holds-and-availability-challenges) describes. Only one
challenge of a quote is open at a time. A quote decided once in a signing key's epoch is never
challenged again in that epoch.

A vote that ends without upholding the challenge costs its challenger at least the forfeit, whoever
opened it. A rejected vote forfeits the whole bond. Any other such vote forfeits 20% of it. Without
quorum, no one who could have opened or voted in the challenge is paid that 20%. The member that the
checkpoint names is not paid it either. A challenge of a member's own checkpoint from another address
therefore costs that member the forfeit too.

A forfeit without quorum is house capital. Before the vault's exit starts, the vault books it as
surplus. From the exit's start the vault takes no deposits, so the forfeit goes to the vault's
governance, the timelock, which receives the house remainder too. A vote resolved after the exit
settled therefore strands nothing in the vault.

A quote is every field the challenge names. A challenge that names another mid or time for the same
instruction, market and source is a challenge of another quote. It therefore cannot block a
challenge of the quote that the log holds.

**The rule voters apply.** A quote fails when it lies more than its market's tolerance outside the
range of its source's published history within a window around its time. The history is the
venue's trades for crypto, and the vendor's quotes for the other classes. With none, it is the
venue's or vendor's one-minute candles or bars.

With neither, the answer is inconclusive. The answer is also inconclusive when every quote in the
window shows the market crossed. A crossed market's bid is above its ask. The answer is inconclusive,
too, when no voter can read the source.

A voter that cannot read the source itself abstains, for want of a key or because its reads fail. It
commits nothing, so it moves neither the revealed weight nor the quorum. An inconclusive answer
therefore means that the history itself cannot settle the quote.

The window is 30 seconds either side of the quote's time. The trading server re-dates a quote when a
ping reply confirms that a venue's price has not changed, as [Price feeds](#price-feeds) describes.
A re-dated quote is judged at the time that the log gives it.

The proposed tolerance for crypto is 15 basis points. The proposed tolerance for each other class
is its divergence limit. The contract keeps the rule as numbered sets. Only the timelock may add a
set, and only within bounds that the deployment fixes. Each challenge is judged by the set that
applied when it opened, so a change of rule never reaches a vote already under way.

A challenge also specifies the rule set that its challenger read, and the most that the challenger
pays as its bond. The contract rejects the challenge when another rule set applies by the time the
challenge lands. The contract also rejects the challenge when the bond is higher than the
challenger's maximum. A challenger is therefore never judged by a rule set that it did not read, and
never pays more than it agreed to.

A voter answers inside when no quote at that sequence number matches every field that the
challenge names. The mid must match as the log writes it. Such a challenge names no logged price. A
log that voters cannot get makes the answer inconclusive, since proving that is the availability
challenge's role.

**The vote.**

- A staker votes in two steps. It commits to a hidden answer for 12 hours, then reveals it for 12
  hours. A reveal that does not match its commitment counts for nothing.
- A voter's weight is its own stake, with its pending unstake and self-bond, at the block before
  the challenge opened. The account casts it itself, whatever it delegates.
- At its commitment, 10% of the voter's weight is reserved in `Staking`. Stake that another open
  vote has reserved counts only for what is left.
- An answer wins with more than half the revealed weight. The quorum is 20% of total stake, and a
  vote whose revealed weight falls short of it has no quorum. A vote with no winning answer, or
  without quorum, ends inconclusive.

**The outcome.**

- **Upheld.** The checkpoint's signing key's epoch is struck as [Fault proofs](#fault-proofs)
  describes. Payments pause and the next member is promoted. The challenger's bond is returned. The
  member the checkpoint names loses its whole self-bond. Half of it is held for the member's appeal,
  and the challenger takes the rest.
- **Rejected.** The hold ends. The voters who answered inside share the bond.
- **Inconclusive with quorum.** The hold ends and the bond comes back less 20%. Every voter who
  revealed shares the 20%.
- **Without quorum.** The hold ends and the bond comes back less 20%. The vote pays no voter, so an
  account that the challenger reveals from gains nothing. The 20% goes to the vault as house
  capital, whoever opened the challenge.
- **Slashes.** A voter who revealed the losing answer loses 10% of its weight. A commitment never
  revealed loses 1% when the vote runs to its end. The winning voters share both slashes. In an
  inconclusive vote with quorum, every revealed voter shares them. Without quorum, the slashed MONKEY
  stays in the `PriceVote` contract, so a member gains nothing by challenging its own quote.
- **An inconclusive answer.** A voter who answered inconclusive is never slashed. It is paid only
  when the vote ends inconclusive with quorum.
- **Closed.** A challenge whose checkpoint another dispute struck first closes. Its bond returns
  whole, and every voter's reservation is released without a slash.

Each step waits for someone to call it. Anyone resolves a vote once its reveal window ends, and
anyone settles each voter, which slashes or releases it. Each winning voter then claims its share,
and the bond escrow pays the USDC part to the voter on request.

`engine vote`, run beside `engine watch`, does each step for one staker's key. It keeps the
reference range each decision was judged against: its kind, its lowest and highest price, and how
many trades, quotes, candles or bars it held. `engine vote --show` prints it. The trading server
raises Warning `price_challenged` while a price challenge holds one of its checkpoints. It answers
nothing, since the voters decide.

**Known limits:**

- One honest watcher must notice a false quote and challenge it within the checkpoint's window.
- A new rule set, or the settlement of a lost challenge that raises the bond, can land just before a
  challenge. The contract then rejects the challenge, and the challenger loses only its gas. The
  challenger must read the rule set and the bond again, and challenge again within the checkpoint's
  window.
- The stake that votes decides, and a quorum must take part. At launch, the launch operator's
  stake share decides these votes.
- Commit and reveal hide each answer until the reveal. They do not stop a staker from selling its
  vote, or a contract from paying for a revealed one.
- A skew inside the tolerance passes every vote. A signer writing its own quotes can move every
  source of a market together, so the divergence limit never fires. The watcher calibration,
  `research/watcher-calibration`, estimates what such a skew takes a day at launch flow:
  - about $40 million from crypto client fills, at 15 basis points past the window's trades;
  - about $5.3 million from the index, commodity and equity classes' client fills, at their proposed
    10 basis points;
  - up to $114 million in crypto and $13.6 million in the index markets from the signer's own round
    trips, until the house's loss trigger raises the spread. Crypto's round trips then take about
    $23.2 million a day.
- The stake that decides a vote must sit online. `engine vote` signs with the staking account's own
  key, so the voter's host holds the key that controls that stake.
- A quote from a source that the voters cannot read ends inconclusive, not failed.
- No launch market has a signed on-chain price report. A market that gets one can be settled by it
  through a dispute contract the timelock adds.
- A vote without quorum leaves the silent voters' slashed MONKEY in the `PriceVote` contract for
  good.
- A member knows which quote it forged, so it can challenge that quote first. An upheld vote then
  strikes its epoch and ends its turn. It holds half of the member's self-bond for an appeal and
  pays the member only the other half, as the challenger. A self-reported fault therefore costs the
  member half its bond, unless stakers uphold its appeal of that half
  ([Appeals of a held self-bond](#appeals-of-a-held-self-bond)).
- The replay dispute game, [fault proofs](#fault-proofs) and [input proofs](#input-counters) hold the
  same half.
  [Availability challenges](#holds-and-availability-challenges) burn it at once.

## The replay dispute game

The replay dispute game settles a challenge of a checkpoint whose state root the published
instructions do not produce. The vault's timelock names the game only once the zero-knowledge
program that proves one step and its verifier on chain are deployed, and a prover of that program
runs. An unnamed game can neither take a bond, hold a checkpoint nor strike one.

### Challenges and defences

Anyone may challenge a checkpoint inside its window. The challenger posts the current replay bond,
which the bond escrow holds, and names the state root and instruction prefix it says the
checkpoint's instructions reach. The challenge holds the checkpoint and every later one until it
ends. Several challenges may hold one checkpoint, and each ends on its own.

A challenge takes at most four defences, each a separate game between the challenger and that
defender. Every defence opens within the first move's 30 minutes:

- One defence is reserved for whoever the checkpoint's signing key authorizes with both halves of
  its signature. For a checkpoint of an epoch that has ended, as a promotion ends one, the current
  signing key authorizes it instead. A checkpoint thus keeps its defence when its key has left with
  its member. It posts no bond. The self-bond of the member the checkpoint names, which a strike
  takes, stands behind it.
- Three defences are open to anyone. Each posts the current replay bond, which the game holds
  itself. A watcher whose replay reaches the checkpoint's root and instruction prefix, from a parent
  whose root and prefix it reaches too, may take one.

A challenge and an open defence each name the posting that their caller judged: its sequence
number, signing epoch and posting time. The game refuses a challenge when the store holds a
different posting at that sequence number, as after a reorganisation. It refuses a defence that
names a posting other than its challenge's.

A defence does not read the store. Within the first move's 30 minutes, while one of the four defences is
free, a defence can still open after its checkpoint is struck, until someone closes the challenge.
A defence that posted a bond gets it back when the challenge closes.

A challenge and an open defence also specify the most that their caller pays as the bond. The game
rejects either call when the current replay bond is higher by the time the call lands. A caller
therefore never pays more than it agreed to. The watcher sets each maximum to the bond that it read
at the latest block its custody providers agree on.

Another checkpoint at the same sequence number and epoch would need that epoch's key to sign twice,
which a fault proof strikes. The struck checkpoint's challenges then close with every bond returned.

The trading server uses the reserved defence to defend its own checkpoints, and pays only gas for
each defence, however many challenges come at once. It opens each defence, plays each game and
settles the challenges as tasks of their own, up to 16 at once. Openings go first. A further game
waits for a free place, and the game that has waited longest takes it.

One relayer sends every transaction of the trading server's defences. The transaction whose move is
due soonest goes first, and each waits to land while the next is sent.

Take a chain that lands a transaction two minutes after it is sent. A test against a simulated
chain shows sixteen challenges opening their defences and sending their first moves in about four
minutes. Those four minutes are the time of two landings, one for the defences and one for the
first moves. The time each move takes to compute comes on top.

Each side stores the engine's state at each checkpoint it passes, as it follows its own copy of the
log. A replay starts from the newest state stored before the place it needs. A move therefore
replays at most the instructions between two checkpoints. A round also stores the state at the start
of its range, and a spare state at each of its points that stands at least 4,096 instructions before
the next. The game's next round starts at one of those points, so it replays only its own range.

Games of one checkpoint that ask for the same claims compute them once. Games that narrow to one
instruction replay to it once. Every later round inside that instruction starts from the state
stored before it.

The replays that run at once are the server's cores less two, at most four and at least one: two on the
production guest's four vCPUs. The follower's pass, and the claims a game computes inside an opening
or an answer, take a place among them too.
An opening also takes a place among the openings that hold an engine, the same number, before it
loads its engine. A game waiting for a place holds no engine.

The states take at most 2 GiB, compressed. Past that, the state
stored or read longest ago goes first. Spare states are treated the same as any other state. So the
states of old checkpoints go before a running game's spares. A replay whose state was removed starts
from an older state, or from the newest daily snapshot that can be read.

A round whose copy does not stand at the agreed claim at its start forgets the claims and the states
it used. A round that fails only at its end keeps the state at its start, which the agreed claim
proved. The trading server also checks the root its follower reaches at each of its own checkpoints.
A root that differs makes it forget every state and follow its log again from the daily snapshot. A
root that still differs on that pass is false, and the follower follows on past it.

A daily snapshot is the host's file too. A snapshot is false when the root of the first checkpoint
after it differs from the one its replay reaches, or when its next instruction does not apply to it.
A game's round whose replay does not stand at the agreed claim at its start proves the snapshot it
started from false as well.

The trading server refuses a false snapshot and replays from an older one. A false snapshot pages
nothing, because the directory also keeps snapshots of a history that the log was cut back from,
and those miss honestly.

The figures below were measured on a log of launch flow on the launch book of 100,000 accounts, with
checkpoints 100,000 instructions apart. The host was limited to four cores, as the production guest
is, so two replays ran at once. A state took 11 MB, compressed, and about two seconds to store.
One challenge's first round of claims between instructions took 53 seconds. Its opening inside an
instruction then took 34 seconds more.

Four challenges of one checkpoint at once took 53 seconds for that round, which they computed once.
Their openings then took from 32 to 51 seconds more. Sixteen challenges at once took 54 seconds for
the round, and from 93 to 212 seconds more for their openings. Each is far inside the first move's
30 minutes.

Each measured group was one, four or sixteen games of one checkpoint, each opening a different
instruction. A move's opening first checks its starting state against the agreed claim, which builds
a state tree, and then builds the tree of its copy for its claims. The bench's opening does both.
With every opening inside one instruction, the openings of sixteen games took from 81 to 199 seconds,
so the openings do not share their work.

An opening takes a place among the openings before it loads its engine, and as many openings
as replays can hold one at once. So the memory of an opening is held by at most two openings on the
production guest, whatever the number of open games. Each running opening added about 3 GiB to the peak:
its engine, the copy and the state trees of the check and of the copy. The bench asserts that no more
openings held an engine than the replays' limit.

The bench runs each game as the trading server does. A game is a task of a tokio runtime, and its
replays and opening run on the runtime's blocking pool, the opening taking its place first. The bench
measured its process's peak resident memory, sampled while a group ran. The host was limited to four
cores, and each group size ran in a process of its own.

Built for `x86_64-unknown-linux-musl`, as the enclave's node is, one game peaked at 4,915 MiB and
two at 8,343 MiB. Four peaked at 8,342 MiB and sixteen at 8,351 MiB. The peak follows the replay
limit, and no allocator setting is needed.

Built for glibc, as the host's and the watcher's builds are, the same games peaked at 6,206, 9,135,
11,451 and 22,229 MiB. There each blocking thread that ran an opening keeps the memory it freed in an
arena of its own, so the peak grows with the threads that ran openings. `MALLOC_ARENA_MAX` limits the
arenas there and does nothing in the musl build.

The challenger must win every game to strike the checkpoint, and the first defence to win ends the
challenge. The cap bounds the proofs that an honest challenger of a false root must make to four,
one for each game. The reserved defence means that an open defender who loses on purpose cannot
strike an honest root.

While a challenge's games play, the trading server and the watcher each end any game of it that
they are not party to, once that game's move is past due. Anyone may do so. A game that its party
abandons therefore holds the checkpoint no longer than its own deadline.

The trading server that holds the turn opens the reserved defence from an account of its own.
Its key signs only the digest that its own configuration gives for the game, the challenge and that
account, whatever the custody providers answer. Only the account that holds a defence can move its
game, until a hand-over below gives it to another.

The trading server plays each defence its account holds for as long as its process runs, also
after it hands the turn to the next member. The member that holds the turn then leaves that defence
to the first member's trading server while that server plays it.

A member whose process stops leaves its defence's moves unmade. Once a move it owes has waited half
a move's time, 15 minutes at launch, the member that holds the signing key takes the defence over.
Its trading server computes the move before it sends the hand-over. If the first member makes its
move meanwhile, the game rejects the hand-over and that member keeps its defence. Otherwise the new
account makes the move as soon as the hand-over lands, and every move after it.

The key signs the hand-over on both halves of its pair. The digest covers the deployment, the game,
the defender it takes the defence from, the new account and the defence's last hand-over. The game
checks the hand-over as it checks the defence's opening. Each signed hand-over therefore moves the
defence once at most.

The member that a checkpoint identifies, whose self-bond a strike slashes, can also defend it. It
signs the same hand-over with both halves of its admin key pair, as the registry records the pair.
It opens the reserved defence, or takes it over, when the key has moved on to a member that does
not defend the checkpoint. The reserved defence posts no bond. A reserved defence that wins is paid
to the account that defends it when the game ends.

A defence changes hands only after its defender has left a move it owes unmade for half the move's
time. A defender that would have made the move later in that time can still lose the defence. The
game opens an empty slot by a hand-over only once half the first move's time has passed. Each move
changes hands once at most, also across a pause for a publication, so a new defender keeps the rest
of its move.

A watcher's copy stops at the first entry whose events a replay does not compute, and the watcher
pages `watch_replay_refused`. The guardian's pause and its retirement of the signing key answer such
a log. From then on the watcher judges no newly posted checkpoint, even one its copy reaches. It
plays on the games it holds from that copy, challenges each checkpoint it found false before the
copy stopped, and defends a checkpoint the copy reaches.

### The rounds

Each game splits its range 16 ways a round. The checkpoint's parent, whose root and prefix both
sides take as agreed, starts the range of instructions, and the checkpoint ends it. In each round:

1. The defender posts 15 claims, a state root and an instruction prefix each, at evenly spaced
   points of the range.
2. The challenger posts the same 15 claims again with 15 of its own.
3. The game keeps the first sub-range where the two sides' claims differ.

The interval cap keeps this to five rounds. Each move has 30 minutes from the move before it, and a
side that misses its move loses. The defender's first move is due 30 minutes after the challenge,
however late its defence opened.

With one instruction left, the defender posts that instruction's input commitment, its seal, its
timestamp and the digest its log entry hashes to. The digest must extend the agreed prefix to the
prefix the defender claimed.

A challenger takes as its own any defender claim whose prefix is not its log's prefix at that
point. A defender that forks the prefix onto another instruction is therefore never disputed at the
fork. Every range the game keeps from there ends at a prefix of the challenger's log, or at the
checkpoint's own prefix. No instruction's digest extends a forked prefix to either. Such a
defender cannot open the instruction it narrows to, and loses when its time runs out.

A prefix over the events that the log's entries carry is not a fork. A defender whose log carries
events that a replay does not compute is disputed at the first such instruction. The proof then
decides the digest against it.

The availability contract can publish an instruction of at most 16 MiB with a seal of at most 503
bytes. A defender that names a longer instruction or a longer seal loses the game, because no one
could publish that instruction.

When both are within those limits, the rounds go on over the instruction's steps:

- Step 0's claim is the agreed state root and the hash of the instruction's first step, which the
  game computes on chain from the input commitment.
- The last step's claim is each side's state root and digest.
- Every claim between is a state root and the hash of the instruction's continuation.

Eight rounds reach one step. Both sides then post, within one move, the accounts and keys that the
step reads. A side that posts nothing has posted an empty list. The game rejects a list of more than
150 entries when it is posted.

### Proof and verdict

Anyone may then open a verification session of the step's proof within six hours. A session that
verifies within an hour of its opening decides the game, and the first to verify decides first.

The proof must come from the program of the release that the vault named as current when the
checkpoint was posted. The store records that release with each checkpoint. Neither a later upgrade
nor the release that the checkpoint's turn names changes which program judges the checkpoint.

A side proves with the prover that its configuration sets. The side builds the program's input from
its own log and the two posted lists. It runs the program on that input natively, which gives the
statement the proof makes. Its prover then proves the input with the release's program through SP1,
and checks that the proof states that statement.

Only once the proof is made does the side open a session, so a slow proof uses none of a session's
time. The side sends the verifier the proof's transactions, which numbered 69 for each proof
measured on the test host. The side decides the game once the session verifies.

The proof's input is public, and the verifier checks the proof on chain. A prover can therefore
delay a proof, or fail to make one, but it cannot make a false proof pass.

The proof's verdict ends the game:

- A malformed instruction loses for the defender, who posted the input commitment.
- A list that weighs more than 150 accounts and keys, once closed over account families, loses for
  its side. Two such lists lose for both.
- Otherwise, the side whose claim after the step equals the proof's wins. A proof that matches
  neither side's claim loses for both.

With no verified proof by the deadlines, the game is inconclusive. An inconclusive challenge leaves
the checkpoint standing. The guardian's pause and its retirement of the signing key remain the
backstop wherever no proof can decide.

Concurrent games that reach a proof compete for a side's prover. The prover makes a few proofs at a
time, one by default, and the game whose proof window closes first goes first. Games that narrow to
the same step with the same lists share one proof. A reserved game left with no proof is
inconclusive, and an inconclusive game never strikes. Contention for the prover therefore costs the
challengers their inconclusive shares, and cannot strike an honest root.

### The instruction's publication

From the end of the rounds over instructions until proving opens, either side may ask once for the
disputed instruction to be published on chain. The side that asks posts a deposit equal to the
current availability bond, which the game holds. Every clock of the game stops until the
publication is answered, then resumes with the time it had left.

The request specifies the most that the side pays as the deposit. The game rejects the request when
the current availability bond is higher by the time the request lands. The watcher sets that maximum
to the availability bond that it read at the latest block its custody providers agree on.

The publication has three outcomes:

- If the publication matches the defender's input commitment, the deposit pays the publisher's gas
  at the availability contract's rate. The rest returns to the side that asked.
- If the publication contradicts the defender's input commitment, the defender loses the game, and
  the deposit returns. A published log entry whose framing fails counts as a contradiction.
- If nothing is published by the deadline, the defender loses the game, because the defender posted
  an input commitment that it did not back. The deposit returns.

The trading server's availability responder publishes each instruction that its defences open with,
and a watcher publishes the instruction that its own defence opened with. A request names one
posting of the checkpoint, so a checkpoint posted again at the same sequence number under a later
signing key shares no request with the earlier one.

A request strikes nothing by itself. The request names the prefixes that one defender posted, and a
defender that loses on purpose can post prefixes that no honest log holds. A contradicting or
missing publication therefore ends only that defender's game. The challenger must still win every
other game, including the reserved defence.

### Payouts

The bonds of each game are paid as follows:

- A defence that loses pays its bond to the challenger.
- A defence that wins takes back its own bond and is paid the challenger's bond, less the escrow's
  inconclusive share, which is house capital. The rest stands in for its cost, because nothing on
  chain measures what a proof costs to make.
- The reserved defence posted no bond, so it pays, takes back and forfeits none of its own.
- When the challenger wins every game, the checkpoint's signing epoch is struck and the challenger's
  bond returns. The member the checkpoint names loses its whole self-bond. Half of it is held for the
  member's appeal, and the challenger is paid the rest. The game holds the same share that the
  availability contract burns.

Another dispute can strike the checkpoint before a game ends. That game then pays out nothing. The
challenge closes instead, and every bond and deposit returns to the side that posted it.

The vault books every inconclusive forfeit as house capital, as a surplus:

- the escrow's inconclusive share of the challenger's bond;
- the same share of the bond of each defence that reached the proof with no verified proof;
- the whole bond of a defence whose claim and the challenger's were both false.

Once the vault's exit has started, the vault books nothing more. The game then pays house capital
to the vault's governance, which the exit pays the house's remainder to.

A challenger that defends its own challenge from a second address therefore pays at least the
escrow's inconclusive share of its bond. It pays that share when its own defence wins. It pays both
shares when it defends from an open slot and lets the challenge go inconclusive.

Each such challenge, once it settles, sets the replay bond to twice the bond it posted, unless the
bond is already higher, up to the escrow's cap. Challenges opened together therefore double it once.

### Known limits

- The game settles disputes over logs written under protocol version V116 or later. A step under an
  earlier version cannot be proven, as [Replay disputes](#replay-disputes) describes. The game does
  not check a log's version on chain. The launch log starts at the latest version.
- The game judges a checkpoint's root over the instructions that its own prefix commits to. A
  checkpoint whose prefix names another history than the published log is judged over that history,
  which its signer can publish. A fault proof strikes such a checkpoint where a signed log head or
  instruction seal of its epoch names the published log at the same sequence number.
- The member that holds the signing key opens the reserved defence, and the key moves with each
  turn of the epoch. For a checkpoint of an earlier turn, the member that holds the key now opens it
  from its trading server. If neither member defends the checkpoint, or the defence loses its game,
  a strike takes the self-bond of the member the checkpoint identifies.
- The member the checkpoint identifies can open its reserved defence or take it over only by hand,
  as
  [Take over a reserved defence by hand](../ops/runbooks/deploy-and-rollback.md#take-over-a-reserved-defence-by-hand)
  describes.
- Another member may hold the key and leave a member's checkpoint undefended. The trading server of
  the member the checkpoint identifies pages nothing then. Its operator must watch the game and sign
  the hand-over by hand.
- A member that holds the signing key takes a reserved defence over only while its own process
  runs. Suppose that no member that holds the key runs before a move falls due. If the member the
  checkpoint identifies does not take the defence over by hand either, the defence loses its game.
  Only the open defences can then keep an honest checkpoint standing.
- The registry records a member's admin key pair only while the member is registered. A member that
  deregisters can no longer open or take over its checkpoints' reserved defences, though its
  self-bond stays at stake until its cooldown ends. A member should therefore stay registered until
  the checkpoints of its last turn have left their challenge window.
- The settlement of another challenge can raise the bond above a call's maximum just before a
  challenge, a defence or a request lands. The game then rejects that call. The rejection costs the
  side that sent the call only the gas.
- A side whose call the game rejected must read the bond again before it resends the call. A resent
  challenge must land inside the checkpoint's challenge window, and a resent open defence inside the
  first move's time. A resent request must land before the game's pending move is due.
- Each side reads the game at the latest block that its custody providers agree on, which the chain
  can still replace. It reads each challenge again until the chain's final block holds it or its
  first move's time has passed. A reorganisation deeper than that can hide a challenge from a
  defender.
- The game keeps each move's claims only as a hash, which the next move gives again. A side reads
  the claims and lists the other side posted from the game's logs. It checks them against the hashes
  the game keeps, but it needs an endpoint that serves those logs.
- Each side computes every claim by replaying its own copy of the log from a state it stored. After
  a start, the trading server's follower replays its log from its newest daily snapshot, storing a
  state at each checkpoint it passes. Until it passes the checkpoint before a move's range, the move
  replays from that snapshot, which can be nearly a day of instructions back.
- The watcher replays its whole copy when it starts, before it follows. That replay checks seals on
  several threads, at about 6,300 instructions a second, so a month of launch flow takes about ten
  hours.
- Its dispute follower then replays the copy again from its first instruction, at the first dispute
  poll. That replay runs on one thread. A round's replay on the launch book ran at about 2,700
  instructions a second, which puts the same month at about a day. Until both replays end, the
  watcher sends no challenge, defence or move. It misses every move due before then, and loses
  those games.
- A game holds up to two engines while it computes the claims inside its instruction, beside the
  replays that may run at once. Games of many checkpoints at once share the server's cores and
  memory, so a game's move can still be late.
- Each move first checks that the copy stands at the claim the game agrees at the round's start, so
  a copy the host changed plays no move.
- The trading server never raises a transaction's fee. A transaction that the chain keeps waiting
  for its fee holds every later one from the relayer behind it until it lands.
- A transaction that the chain drops holds the relayer's later transactions behind it. The trading
  server stops waiting for it once the endpoint no longer knows it, about ten seconds on. If its move
  is still due, the trading server sends it again at its next poll, at the dropped transaction's
  nonce, and the transactions behind it then land. If nothing is sent at that nonce, the
  transactions behind it wait up to six minutes, and their moves are sent again at the next poll.
- The trading server writes a checkpoint at every interval cap only while nothing withholds its
  signature. A retired signing key, collateral that does not reconcile, or the first reconciliation
  after a restart each pass the cap. So do a crash between an instruction and its checkpoint entry
  and a hold while the input proof could strike the checkpoint. The store then refuses every later
  checkpoint.
- After the guardian retires the signing key, the first checkpoint that a new key posts covers
  everything sequenced during the retirement. The store refuses it once that passes the interval
  cap.
- The chain counted from the last final checkpoint falls behind for good once a second checkpoint
  covering less than the interval cap is signed before the first is final. If the first then goes
  stale, the next checkpoint passes the cap.
- After the trading server moves onto that chain, its next checkpoint marks the move. When an
  interval closes before that checkpoint is written, a restart reads the move as a link of the
  chain, and goes on from the chain it had left.
- A promotion installs a new signing epoch, so the store refuses every checkpoint the outgoing key
  signed and did not post. When more than the interval cap went unposted before the promotion, the
  promoted key's first checkpoint over the vault's latest passes the cap, and the store refuses it.
- A step that the witness rejects, as listed in [Replay disputes](#replay-disputes), cannot be
  proven. A dispute that narrows to such a step ends inconclusive.
- A side proves on its own machine or on a cloud instance that it starts for the proof. On the
  24-core test host, a proof of one step of an order took about 4 minutes and 23 GiB of memory. A
  step at the guest's budget takes up to the whole proof window there.
- The trading server's enclave image holds no prover, so the trading server proves on a cloud
  instance. The cloud provider holds the step's input and the proof, both of which are public. The
  provider can delay a proof or reject an instance, but it cannot make a false proof pass.
- A running cloud instance that the side cannot delete keeps costing money until the cloud deletes
  it, at the prover's `max_run`. An instance that host maintenance stopped keeps its disk, and its
  cost, until a side's sweep deletes it.
- A game that reaches its proof with no side able to prove it ends inconclusive and strikes
  nothing.
- A side pages when its proof cannot finish in time, in three cases:
  - the release records a program that none of its prover's guests has;
  - the proof still waits for the prover, and less than a quarter of the proof window is left;
  - the window closes with no session of the proof open.

## Sub-accounts

A wallet may open up to 10 sub-accounts. A sub-account's address is
`CREATE2(factory, keccak256(abi.encode(owner, index)), init-code hash)`, under the factory that the
log records, `SubAccountFactory`. The factory's clones are EIP-1167 minimal clones of one
implementation.

The vault and its exit pay a sub-account as any account, at that address, whether or not anything is
deployed there. Anyone may deploy the owner's clone there through the factory. Only the factory can
create code at that address. The clone takes its owner at creation, in the same call, and nothing
changes it.

Anyone may call the clone's `sweep(token)`, which pays its whole balance of the token to the owner.
Neither contract has an admin or an upgrade.

### Signing and transfers

The owner's key signs every request for a sub-account, with the sub-account's address as the signed
`account`, on the sub-account's own nonce sequence. A signature for one of the owner's accounts
therefore never passes for another. The current operator key signs for no sub-account, as for no
account.

A sub-account is screened, and checked for a declaration, as its owner. A transfer moves at most
what its source could withdraw. Unfinalised principal therefore stays in the account to which it was
credited, and a reversal's write-offs fall on that account. A sub-account cannot withdraw through
the vault's `withdraw`.

### The owner's standing

A sub-account's standing is its owner's:

- Each account keeps its own volume book. The owner's tier is the one that all of its books reach
  together, day by day. Each of its accounts trades at that tier, with its benefits, margin floors
  and limits.
- Each account's markouts score the owner's one toxicity score, whose add-on prices every account of
  the owner.
- Each account's realised results and write-offs join the owner's result for the reward period. The
  owner's one ledger therefore takes a sub-account's write-off as its own debt, and the owner alone
  holds the entitlement.
- The owner's weight is forfeited for a reward period that ends while any of its accounts holds
  negative cash.

A claim mints to the owner as to any account, so `MonkeyMinter` has no rule for sub-accounts. Under
protocol version V98 and later, a sub-account's standing is its owner's. When that version
activates, the engine joins each sub-account's toxicity score, open reward period result and
emission ledger to its owner's.

An entitlement that a sub-account earned under an earlier version stays at the sub-account's
address. A claim of that entitlement mints MONKEY to the sub-account's address, and the clone there
sweeps it to the owner.

### Recording the factory

The trading server records the factory once, from its configuration. Before it does, it reads
through the custody quorum, at a final block, that these hold:

- the factory and its implementation run the runtime code whose keccak-256 the configuration pins;
- the minimal clone of the implementation hashes to the configured init-code hash;
- the factory derives the address that the engine derives.

Every start reads them again, on a log that has recorded the factory too, and will not start on
any that differs. The pins are the code that this tree's contracts compile to, which a release's
configuration must name.

No vote records the factory, so the release's configuration alone names it. The trading server
records it only under protocol version V98 and later, which give a sub-account its owner's standing.
No log therefore opens a sub-account with a standing of its own.

Known limits:

- One sub-account can lose more than its equity while another of the same owner profits, and the
  house takes the shortfall, as with two wallets. A report of this alone is not a new finding.
- The trading server's check binds the code that the factory and its implementation run to the
  release's pins, at the final block that its start reads. Neither contract can change its code,
  having no upgrade or self-destruct, so the read holds for the factory's life.
- Each sub-account keeps its own request rate, working-order limit and session-key introduction
  budget. One wallet with ten sub-accounts therefore has eleven of each. Its screening takes its
  owner's share of the API's screening capacity.
- Ether sent to a sub-account's address stays there, and a token that the owner cannot receive stays
  in the clone.
- A round trip is matched within one account, as its positions are its own. Opposite fills at one
  index in two of an owner's accounts each count toward its volume, and each score its toxicity.
- In the score, the markouts of such fills cancel while their weights add. The same is true of any
  fills without edge, such as one account's own buys and sells as the index moves, at the same
  spread on each fill. A report of this alone is not a new finding.

## The vault's governance

The deployment's multisig proposes changes through a timelock with a nonzero delay, which is three
days at launch. The timelock lifts a withdrawal pause, changes the deposit pause, and names the
release that may hold the enclave's keys.

### Releases

While the registry's `rotationEnabled()` is false, the timelock sets one launch measurement and
configuration hash as the current release. Nothing else changes that release then.
`rotationEnabled()` is false while rotation's switch is off and no drawn turn names the operator.

Turning rotation off leaves the vault naming the release that its keys are on. Once an installation
ends the drawn turns, the vault names no release until the timelock names one.

While rotation is on, the timelock approves releases for the current operator. That operator's
candidate account moves the vault's current release to one of them, withdrawing the approval of the
release it leaves.

A release belongs to the first candidate that the timelock approves it for, or installs on it. The
deployment's release belongs to the deployment's operator. The registry rejects a release for any
candidate but its own.

### The signing key

The timelock installs the vault's signing key, a pair of the enclave's address and its ML-DSA-65
key's id. While rotation is on, it can install only the enclave address that the current operator
registered.

The vault also moves its signing key, with no timelock, to a member's vouched standby key pair when
the schedule promotes that member, as [liveness and promotion](#liveness-and-promotion) describes.
The pair is the key's address and the id of its ML-DSA-65 key, which the schedule recorded when it
registered the key.

The timelock alone points the vault at another `PqVerifier`, the contract that checks the ML-DSA
half of its signing key's signatures.

### The minter and the registry

The timelock also names the vault that `MonkeyMinter` mints against, which must be a vault under the
same timelock. It moves the minter to another vault only once the guardian has retired the current
vault's signing key, so that vault's roots claim nothing more.

The timelock also names the vault and the schedule that the registry follows. They must be built for
the registry, over a `LogHeads` contract that follows that vault. The timelock changes them only
under these conditions:

- rotation is off;
- no drawn turn of the schedule that the registry follows runs;
- no drawn turn of the schedule that the change names runs. Such a turn can run only when the
  registry named that schedule before, and it drew turns then;
- the guardian has retired the signing key of the vault that the registry follows.

A change that names a first schedule for that vault does not need the retirement.

A vault reads its registry's schedule. After either change, it therefore reads one that drew none of
its turns, and names again the release that it held before its own turns.

The vault promotes a signing key, and hands out a turn's generation, only for the schedule that the
registry names. A schedule that the registry has left therefore cannot act on the vault that it
follows, and draws no turn and witnesses no slot. Each `LogHeads` contract follows one vault for
good. The `LogHeads` contract of a vault whose signing key is retired therefore accepts no head.

### The guardian

The vault's guardian is fixed at deployment, and the deployment sets it to the same multisig, which
acts as guardian without the delay. The guardian may pause withdrawals and USDC distribution claims
for seven days, and it cannot extend that pause. It may also retire the signing key.

After a retirement, the vault rejects withdrawals, checkpoints and promotions until the timelock
installs a signing key. Its roots prove no MONKEY or USDC claim until that signing key posts a
checkpoint. An exit that starts first rules that checkpoint out.

The vault's exit verifier checks every proof that the vault pays on. The exit verifier also values
the exit's claims. The vault creates the exit verifier in the vault's own constructor. The creation
code comes from a separate contract, the exit verifier's blueprint. The blueprint's code is a marker
byte followed by that creation code.

Before it creates the exit verifier, the vault checks the blueprint's code against a hash that the
vault's own code fixes. So the exit verifier runs the code built with the vault, starts with no
registered claims and serves only that vault. Nothing changes the exit verifier after deployment.

Known limits:

- The vault trusts the timelock's choice of signing key. While rotation is off, the timelock can
  install any signing key. While rotation is on, it can install the enclave address that the current
  operator registered, with any ML-DSA key id.
- The chain does not check the address that an operator registered against an attestation, and the
  registry names no enclave's ML-DSA key.
- The timelock's own delay and roles change through the timelock, after the current delay.
- The vault trusts the timelock's choice of `PqVerifier`. A verifier that accepts every ML-DSA
  signature leaves the ECDSA check as the only check that applies.
- The choice of `PqVerifier` also decides the key store in which standby registrations store their
  blobs, and which verifies a promoted pair. A pair whose blob the store in use lacks verifies
  nothing. Its epoch's checkpoints, withdrawals and binding heads then fail, until anyone deploys
  the key there from its registration's event.
- The repoint procedure deploys every standby record's key into the replacement's store, before the
  repoint and after it.
- The on-chain ML-DSA-65 verifier is ZKNox's, from a branch that has no audit and that its authors
  no longer develop. It is vendored unchanged, and maintained as this project's own. Its agreement
  with three Rust implementations on every published and generated vector is its regression suite.
- The vault requires the ECDSA signature too. A flaw that accepted a forged ML-DSA signature would
  therefore still leave the ECDSA check. A flaw that rejected valid signatures would stop
  checkpoints and withdrawals until the timelock repointed the vault, within the exit period.
- The trading server learns of a pause or a retirement from finalized evidence. For up to one
  finality delay after either, it can still sign authorizations, which the vault rejects.
- The minter trusts the timelock's choice of vault. Once the guardian has retired the current
  vault's signing key, the timelock can point the minter at a contract that answers forged roots. It
  can then mint the MONKEY that the emission schedule has released and no claim has minted.
- While rotation is off, the timelock's `setSigner` already lets it install a key that signs such a
  root on the vault itself. Turning rotation off takes the timelock's delay.
- The registry trusts the timelock's choice of vault and schedule. While rotation is off and no
  drawn turn runs, the timelock can pair the vault with a schedule that promotes any key.
  `setSigner` under the same condition already allows that.
- A vault that the registry has left, or whose schedule it has changed, names the release that it
  held before its turns, in that release's generation. A sealed copy of its keys from then therefore
  opens again. Its signing key is retired by then, so no key that it opens signs for that vault.
- The registry cannot move off a vault that does not answer `checkpointSigner()`, so it will not
  name one. It cannot tell a vault from another contract that answers it.

## MONKEY staking and distributions

`MonkeyMinter` mints each account its MONKEY emissions, and the vault pays each staker its USDC
distributions. Each pays against entitlements proven against the root of any recorded checkpoint of
the current signer epoch, less what the account has already claimed.

A distribution pays out part of the house's net asset value above a reserve, the liquidity floor.
The amount that one distribution can pay out is its distributable excess.

MONKEY is allocated for each reward period, which lasts ten minutes. The engine calls a reward
period an emission period. USDC is distributed for each staking period, which lasts a day at launch.
The staking contract calls a staking period an epoch.

The minter proves against the roots of the vault that it follows. It counts what it has minted each
account across every vault that it has followed. An entitlement that a later vault's log carries
therefore mints only what was not minted before.

The minter never mints more in total than the emission schedule has released by the block's time.
That is the budget of each reward period that has ended, the most that the engine can have allocated
by then. It is counted from the start and the reward period budget with which the minter was
deployed.

The trading server reads that budget and start through the custody quorum, at a final block. It
rejects an emission schedule with another budget or start before it sequences one. It rejects a log
or carried genesis that records one before it writes anything. A false root that passes every check
can therefore redirect only MONKEY that is released and not yet claimed. It cannot mint stake ahead
of the schedule.

Any holder can burn its own MONKEY with the token's `burn` function, which lowers the total supply.
The token's cap is its fixed maximum supply, and a burn frees room under it. The minter still never
mints burned MONKEY again, because it limits what it mints by the total it has minted, not by the
supply.

### The staking mirror

The staking contract holds staked MONKEY, enforces the unstake cooldown, and emits the events that
the engine mirrors from finalised blocks. The trading server mirrors only the staking contract that
the configured registry records as the one it deployed. It checks `InitStaking`'s epoch and cooldown
against that contract alone. A configuration therefore cannot name a contract that merely answers as
the registry's own.

The staking mirror's references to those events, and the anchors that record how far it has scanned,
are part of the state root. The mirror's frontier is the latest finalised block that it has
mirrored. A staking period closes only once that frontier has passed the period's end. No staking
period's close therefore pays a stake set that the mirror has not brought up to the period's end.

The mirror reads a window of finalised blocks in one log read over its range. A strict majority of
the custody providers must agree on it, together with their header at the window's end. A window
that ends at the block that the release tag names must end on the hash that the quorum voted with
the tag.

A window that ends below that block, in a catch-up, is read with each provider's header at the
release tag's block in the same voted answer. That header must hold the tag's hash. Either way, the
window is bound to the release tag's chain. The frontier that the mirror records is read again each
poll.

The headers from the lowest block that an event is in, up to the window's end, are read through the
quorum. Each must name the one below as its parent, ending on the window's end, and each event must
be on its block there. Every event block is therefore on the release tag's chain, whatever backends
answered.

Each such block is also read again by its hash, and the mirror stops if those reads disagree with
the range read. A provider whose log backend holds another fork therefore cannot add an event. A log
backend that lags cannot drop one from a block where it returns another.

### Closing a staking period

Staking periods close in turn. When the mirror falls behind and then catches up, each staking period
whose end it has passed closes in order. Each closes at the stake set that the mirror held when it
passed that end, and no staking period is skipped. A holder that stakes after the mirror's first
completed scan past a staking period's end is therefore paid nothing for that period.

The operator's share of a staking period is split among operators by their sequenced time in office
up to the period's end, however late the period's close runs. The next staking period counts time in
office from that end. An operator that holds back the mirror therefore gains no share by doing so.

### Input records

The staking contract and the operator registry count and hash the events that the engine mirrors
from them. From the staking contract these are `Staked`, `UnstakeCompleted` and `Slashed`. From the
registry they are `RotationChanged`, `Elected` and `OperatorInstalled`.

Each contract keeps the count, a running keccak-256 hash over a record of each event, and each
event's block time (`InputRecords`). A checkpoint's claim about which of them its state consumed can
therefore be checked against the contract's own storage. A record holds the event's topic0, its
block number and timestamp, and its fields. The block number is Arbitrum's own, the one that the
logs carry. The engine shares the encoding and its vectors.

The staking contract also records each account's stake, pending unstake and self-bond, and the
totals, at every change, keyed by block. A read gives the value at the end of a block before the
current one. A vote that reads the block before it opens therefore counts nothing staked in the
block in which it opens.

### Slashing

Only a dispute contract of the vault that the operator registry follows takes stake. The staking
contract asks that vault `isDisputeContract`, and any failure is a rejection, including a vault
without that view. Slashing power therefore follows the registry's custody. The alpha's vault names
no dispute contract, so it slashes nothing.

A dispute contract reserves stake and pending unstake that no other reservation holds. It slashes
only what it reserved, pending unstake first, and releases the rest. An unstake completes only past
its account's reservations.

Under protocol version V110 and later, with the launch vault's dispute contracts, a proven fault
slashes the member's self-bond from its bonded stake. It does so whatever any vote reserved, and the
reservations shrink to what is left. On the alpha's vault, nothing slashes a self-bond, because that
vault names no dispute contract.

The registry qualifies a candidate by the self-bond that the staking contract locks now. A member
slashed below the minimum self-bond therefore stops qualifying. Each slash pays the MONKEY to the
recipient that the dispute contract names, and emits `Slashed`.

The launch vault's dispute contracts slash a self-bond into themselves. Each then pays half of it
to the prover or the challenger. The availability contract burns the other half at once with the
MONKEY token's `burn` function, which lowers MONKEY's total supply by the same amount. The other
contracts hold that half for the member's appeal first, as the next section describes.

Under protocol version V110 and later, the engine mirrors a slash as it mirrors a completed unstake.
The account's stake and the total fall by the slash, and the next staking period's close distributes
on what is left.

### Appeals of a held self-bond

An honest member's fault can look like a cheat's on chain. A data vendor's bad quote, relayed as it
came, can uphold a price challenge. A bug in a release can make every operator that runs it
slashable. A struck member may therefore appeal the half of its self-bond that is due to be burned.

The fault proof, the input proof, the price vote and the replay dispute game each hold that half
when they slash a self-bond. The rest of the bond pays as it would without a hold, whatever an
appeal decides. A challenger's half pays at once, and a prover's half is the epoch's reward. The
availability contract burns its half at once, so an availability fault cannot be appealed.

The member appeals through the `BondAppeal` contract within 7 days of the hold. It names its
grounds, a vendor's error or a release's bug. It posts as its bond the current price bond in the
bond escrow. The appeal contract holds that bond itself, so a lost appeal does not raise the
escrow's price bond.

A struck member appeals as
[A checkpoint was struck](../ops/runbooks/incident-response.md#a-checkpoint-was-struck) describes.
The appeal must come in a later second than the hold, so its block is later than the hold's.

MONKEY stakers then commit and reveal their answers. Each answer weighs the voter's stake at the
Arbitrum block before the appeal, which therefore counts the slash that made the hold. The rotation
set has no part in the vote. The appeal contract takes its terms from the price vote:

| Term | Value |
| --- | --- |
| Commit window | 12 hours |
| Reveal window | 12 hours |
| Quorum | 20% of all stake |
| Slash of a losing answer | 10% of its weight |
| Slash of an unrevealed commitment | 1% of its weight |

A vote puts stake at risk as a price vote does. A commitment reserves 10% of the voter's weight
from the stake that no other reservation holds. Once the appeal is resolved, each voter on the
losing side loses that 10%. Each commitment left unrevealed loses 1%. The voters on the winning side
share what is slashed, by weight.

- **Upheld.** With quorum, more than half of the revealed weight upholds the appeal. The held half
  returns to the member, and the member claims its bond back.
- **Rejected.** With quorum, half or more of the revealed weight rejects it. The held half is
  burned, and the voters who rejected the appeal also share the bond by weight.
- **Without quorum.** The held half is burned, and the bond goes to the vault as house capital. Once
  the vault's exit has started, the bond goes to the vault's governance. Paying the bond to the house
  keeps the member's own stake, as the only voter, from taking it back. A payment that fails leaves
  the bond owed until anyone calls `payHouse`. No voter is paid, and the slashes of silent
  commitments stay in the appeal contract.
- **No appeal.** Once the 7 days pass, anyone can burn the held half.

A vote can end after the appeal period, since a member may appeal on the period's last day. When a
member appeals, the appeal contract records its own address on the hold. Only that contract can then
release the hold. The vault may list another appeal contract that the timelock adds as a
replacement. That contract can neither appeal the hold nor burn it while the first decides it.

An appeal can return the held half and nothing else. The strike stands whatever the vote decides:

- the struck epoch stays struck, and its checkpoints inside their window stay rejected;
- the retired signer stays retired, and the promoted member keeps the turn;
- the prover or challenger keeps its half;
- the member's self-bond is not locked again, so the member stays unqualified until it bonds again.

Known limits:

- A holder of more than half of the staked MONKEY decides every appeal alone, including appeals by
  members it controls. At launch, the launch operator holds that share and controls every member,
  so the burn deters only members that it does not control. This weakens as stake spreads.
- This page applies the watcher calibration's vote model
  (`research/watcher-calibration/model/vote.py`) to an appeal. This page assumes that MONKEY's
  price does not fall, since an upheld appeal makes nothing public that would move it. Each bribed staker is paid
  1% of its own stake. That is its expected slash at the model's one-in-ten chance of losing.
- In that model, a holder with 51% of the stake votes against the member on every appeal. To win,
  the member bribes every other staker and also buys about 2% of the stake. The model's market depth
  is the buying that would double MONKEY's price. At a depth equal to the staked value, winning an
  appeal costs the member about 0.5% of the staked value.
- The held half of the launch self-bond is 0.05% of MONKEY's maximum supply. Buying an appeal
  therefore costs a member more than the held half once the staked value is about a tenth of the
  maximum supply's value.
- Without a majority holder that votes against the member, buying an appeal costs less. These
  figures hold whether 10% or 30% of the other stake votes:
  - With a 25% holder, buying an appeal costs about 0.25% of the staked value. That is more than the
    held half once the staked value is about a fifth of the maximum supply's value.
  - With no large holder, buying an appeal costs about 0.15% of the staked value. That is more than
    the held half once the staked value is about a third of the maximum supply's value.
- The voters who uphold an appeal are paid only what its losing voters lose. The voters who reject
  a rejected appeal also share the bond.
- No trading server or voter process watches for appeals or votes on them. A staker must watch for
  `BondAppeal`'s `Appealed` event itself, and votes by calling the contract, as
  [Run a watcher](../ops/runbooks/watcher.md#appeals) describes.
- An appeal that no honest staker opposes is upheld once its uphold votes reach the quorum, 20% of
  all stake. With no opposing vote, an upholding voter risks no slash. Buying those votes therefore
  costs the member nothing.
- A hold writes a new record in the slashing contract, which adds about 60,000 gas to a strike.
- Only the appeal contract that opened a hold's appeal can ever release that hold. If that contract
  can never resolve the appeal, the held half stays in the slashing contract for good. No other
  appeal contract can return it or burn it.
- After a move to a new vault, the operator registry follows the new vault. The appeal contract
  then accepts no new appeal of the old vault's holds, and the staking contract accepts no new
  commitment to an appeal on the old vault. A member that has not yet appealed keeps its bond.
  Once its 7 days pass, anyone can burn a hold that no one appealed.
- An appeal open at a move to a new vault still resolves, but it counts only the commitments made
  before the move. Unless they reach the quorum, the appeal ends without quorum, and the member
  loses its bond.

### Bug bounty awards

Bug bounty awards are paid from the same distributions. Only a passed vote of the rotation set
approves an award. The engine rejects the command that approves one, or that moves the awards' cap,
when the operator signs it or the trading server sends it. It rejects it in every state, and the
fast path rejects both.

An award's amount must be the scale's amount for its severity:

| Severity | Award |
| --- | --- |
| Critical | 250,000 USDC |
| High | 50,000 USDC |
| Medium | 10,000 USDC |
| Low | 1,000 USDC |

Each staking period's close that distributes pays the queue of awards first, oldest first. It pays
up to the lesser of 5% of its distributable excess and 50,000 USDC. A vote may move that cap to
between 5% and 20%, and between 50,000 and 250,000 USDC. An award that one staking period's close
does not finish stays at the front of the queue.

An advisory is awarded once. The engine keeps each awarded advisory identifier in its state. It
rejects a second award that names one, in any letter case, when its vote applies.

The operator's fifth and the stakers' shares come from what the awards leave. The stakers and the
operator therefore keep at least 80% of every staking period's distribution. Each payment is added
to the recipient's cumulative distribution, which the vault pays as it pays a staker's.

In the vault's exit, the part of an award already credited ranks with the stakers' distributions.
The part still in the queue when the exit starts is lost.

Known limits:

- The staking contract keeps each staker's delegations as amounts, to at most 128 candidates, more
  than the registry lists. An unstake or a slash larger than the staker's undelegated stake reduces
  every delegation in one transaction.
- The limit keeps that transaction to about 3.4 million gas at most, when it empties every
  delegation. That is under a fifth of Arbitrum One's block gas limit, so no staker can make its
  stake too costly to slash.
- After a move to another vault, the old vault's dispute contracts can no longer reserve or slash,
  and anyone may release what they reserved. A slash that they had not finished is lost. A dispute
  open at a move slashes nothing.
- The timelock can name a dispute contract of its choice, and nothing removes one. Such a contract
  can reserve any staker's stake and pending unstake that no other reservation holds, and slash it
  to a recipient of its choice. It can also take any member's locked self-bond, hold any checkpoint
  inside its challenge window for as long as it likes, and strike any signer epoch.
- Reservations are exclusive. Stake that one vote reserved does not count again for another vote
  until it is released. How much of a voter's weight a vote reserves is the vote contract's rule,
  not the staking contract's.
- The host can delay a distribution by holding back the mirror. A delayed distribution pays the
  amount that the house holds above its floor when the period's close runs.
- That amount includes what the house earned during the delay. It is paid to the stake set of the
  staking period that closes.
- The stake set of a delayed distribution also includes the stakes that the mirror's first scan past
  the period's end delivered. A staking period that closes on time includes them too.
- The operator's share of each distribution is split among operators by their sequenced time in
  office. An incumbent whose host delays an elected successor's takeover therefore keeps earning the
  share through that delay.
- In a log from before staking mirror references entered the state root, recovery that can write to
  the log needs authenticated origin seals on the older staking instructions.
- The engine cannot check that an award's advisory is real and published, that its severity is
  right, or that two advisories do not describe one finding. The voters judge those, and the vote is
  only as independent as the stake behind it.
- A proposal opens only while rotation is on and a rotation set applies. Only a member of that set
  proposes it.
- A proposal takes votes from the members of the rotation set in which it opened, at the weights
  that the set adopted. It takes votes only while rotation is on. It also takes them only until its
  window closes.
- A proposal passes when the yes weight first passes two thirds. Because its voters are the members
  of the set in which it opened, it can pass after a later set with no members has taken effect. The
  engine records the pass while rotation is on and any set applies, with members or none.
- A vote that passed applies seven days after it is logged, even if rotation has turned off in the
  meantime. An award can therefore be approved, or the cap moved, while rotation is off. The queue
  is paid whether or not rotation is on.
- An award is paid only when a staking period's close distributes. While the house's net asset value
  is at or below the liquidity floor, or nobody is staked, the queue waits.
- The minter counts released emissions by the block's time, and the engine allocates them by its
  sequenced time. A claim of a reward period's allocation, in a block whose time is before that
  period's end, waits for a later block. That wait happens only while Arbitrum's block time trails
  the engine's trusted time by more than it takes to post and claim the checkpoint.
- Arbitrum's sequencer may set block times ahead of the engine's, within the limit that the chain
  allows it. The minter then releases the reward periods that end in that lead before the engine
  allocates them, and a false root could mint them early.
- A window's range read stands on the custody quorum alone for a block in which it returns no event.
  The mirror therefore passes a block that holds mirrored events when all of these hold:
  - a strict majority of providers have log backends that lag behind their own header at the
    window's end;
  - those providers all return the same events for the window;
  - every event of that block is missing from that answer.
- Reading every block's header, whose logs bloom flags any mirrored event, would catch an event that
  such lagging providers leave out, at one header read per Arbitrum block.

## Binary options

Under protocol version V107 and later, the engine lists yes/no bets on BTC-USD's and ETH-USD's
index, in daily and weekly ladders. It quotes and settles them itself. The operator's signed
volatility level is the one input that the operator supplies.

What the engine guarantees:

- Each ladder is computed in integers, with its strikes, prices, caps and settlement. The inputs are
  the index that the price feeds set and the sequenced time. They also include the protocol
  parameters and the current level. A replay of the log reproduces every strike, fill and payout.
- Each settled strike logs the root over its holders' payouts. A holder therefore checks its own
  payout against the log with the server's proof, without the other holders' rows.
- The operator sets a level only within these limits:
  - inside the underlying's limits;
  - no further from the level that applied when the minute began than a per-minute step;
  - no further from the level that applied when the hour began than a per-hour step;
  - at least 5 seconds after its last set.

  The steps are read over any rolling minute and hour. A level prices only while it is younger than
  the underlying's staleness.
- The operator can therefore move prices only through the level, and only that fast. It can stop
  them only by letting the level lapse, or by not setting one.
- The operator has no instruction that does any of these:
  - sets a price;
  - lists or removes a strike;
  - moves a strike's expiry;
  - changes a settlement;
  - touches a holding.

  Its influence on a settlement is the host's, and the noticed price-rule change that the limits
  below state.
- The limits and steps, the spreads and floors, and the caps move after a notice of seven days or a
  vote. A cap or ceiling that is lowered may take effect at once.
- A fill executes at the quote at the sequenced time, or at the order's own limit, and never turns a
  holding across zero. Its cost leaves the trader's cash, so a holder cannot lose more than it paid.
- The house's loss on a strike and on an expiry is limited by the caps, which are checked after
  every fill, including a sale back. Each strike's cap counts the winning side's contracts, less the
  premiums that side's holders paid. A hedger leaving therefore cannot raise it.
- A fill passes unless it raises a loss measure past its cap. That keeps every holder able to leave.
- A series is quoted under the model with which it was listed. A later change of the terms therefore
  moves no listed strike's price.
- A close-out sells a holder's bets back at the quote before any bad debt is written off. A bet in
  its cut-off waits for settlement, whose payout pays the debt first.
- Reduce-only on an underlying stops new bets on all its binaries, while sales back go on.
- A bet settles at the time-weighted average of the underlying's index over the last 30 minutes
  before expiry. Each interval counts at the index that the market held. It counts as missing from
  the moment the market's quotes stop being fresh enough to price it.
- A window missing the index for more than a sixth of its length, or all of it, voids every strike
  of the expiry. Each holder is then refunded what it paid.
- After the cut-off, 45 minutes before expiry, nothing trades. The operator's level therefore cannot
  move a price at which a trader can still deal.
- A tick is an instruction that moves the engine's time forward when nothing else happens, so that
  scheduled events run on time. The ticks from the expiry pay its holders, at most 50,000 a tick. A
  price or an order sequenced while an expiry is being paid therefore waits behind one such batch at
  most.
- A strike whose holders are not all paid stays listed, its market counting only the holdings left.
  From the first of those ticks, it is marked at what a yes contract pays, 1 USDC or 0 USDC. The
  house's net asset value and the exit therefore value a holding not yet paid at its payout,
  whichever tick pays it.

Limits:

- The level is the operator's. A separate worker holding the operator key reads the volatility index
  of a crypto options venue. The worker limits the level to the range that an update may take now,
  and signs it.
- A level set too low or too high prices bets cheaply or dearly until it is corrected, within its
  step limits. The caps limit the house's loss from a mispricing, but do not eliminate it.
- A stale or missing level stops trading in the underlying's strikes. The trading server raises
  `binary_vol_stale` for it, whether or not strikes are listed.
- Settlement depends on the price feeds, and the host that runs the system controls when its feeds
  reach it. It can make the index missing for up to a sixth of the settlement window, which changes
  the average slightly. The host can also make the index missing for more than a sixth of the
  window, which voids the expiry and refunds each holder what it paid.
- Nothing that the operator signs after the cut-off changes a settlement, with one exception. A
  price-rule change may take effect after the cut-off, in the 15 minutes before the window or inside
  it. It then changes how the window counts its intervals from then on.
- The operator can give notice of such a change seven days ahead. With rotation on, a passed vote
  can make the same change, applying seven days after it is logged.
- A change that would leave the underlying with no price is rejected while binaries are listed on
  it. A host that withholds feeds can change a settlement, within those two outcomes.
- An outage of the index through more than a sixth of the window voids the expiry rather than
  settling it. A feed that is wrong through the window is wrong in the average. The security model's
  [price feeds](#price-feeds) section states what limits a price's age and source.
- The caps are shares of the house's capital at the time of a fill. A fall in capital therefore does
  not shrink what is already held.
- The vault's exit and the house's net asset value value a held bet at the yes price's mid. They do
  not value it at the price at which it would sell back. A holding's position leaf carries one mark,
  and the vault's exit reads that mark as it reads any position's.
- An exit happens only after the system has stopped, so the half of the spread between the two
  prices cannot be traded against. The difference is at most that half spread on each contract held.
- A void expiry's strikes keep their last mark while their refunds are paid. An exit from a
  checkpoint between two of those ticks therefore values a holding not yet refunded at that mark,
  rather than at what its holder paid. For those few ticks, the house's net asset value counts it at
  that mark too.

## Senior notes

Under protocol version V95 and later, outside USDC can enter the house as senior notes. A note is a
claim in USD that grows by a coupon. The house's junior equity is its net asset value less the
notes' value. A note takes losses only after the junior equity is gone. Notes earn no MONKEY and no
share of profit. In the formulas below, `NAV` is the house's net asset value, and `claims` is the
total of every holder's claim.

What the engine guarantees:

- A subscription moves only cash that its account could withdraw, on the account key's signature and
  a screening. It moves that cash to house cash at par, so it changes neither the junior equity nor
  the cash that a staker can be paid.
- A subscription is rejected while staking is not initialised, since the coupon accrues only at
  staking periods' ends.
- A note's value is `min(1, max(0, NAV) / claims)`. Notes therefore lose only once the junior equity
  is gone, and then in proportion to their claims. A holding is worth its claim at that value,
  rounded down.
- NAV here, as for the junior equity and the capacity, leaves out the house's own deposits still
  awaiting finality, which a reorganisation could reverse.
- A staking period's close first reserves what the notes are owed, against both net asset value and
  cash. Only then does it measure its distributable excess. The coupon has by then accrued into
  every holding to the period's end, however late the staking mirror lets the period close.
- What the notes are owed is exactly `min(max(NAV, 0), claims)`, the same amount that the junior
  equity leaves out. The rounding of a written-down note's value therefore never reaches stakers. No
  note principal or accrued coupon is distributed, to stakers, the operator or bug bounty awards.
- Each command accrues the coupon for at most four ended staking periods. A command timestamped past
  more of them accrues four, and is then deferred. The command closes no staking period and has no
  other effect, apart from the cases that a bullet below names. A long gap with no command therefore
  cannot hold the sequencer on one pass over every holder. The trading server's ticks that follow
  accrue the rest, as they catch up rollovers.
- A change of terms waiting to apply takes effect at its time, as the accrual passes it. No staking
  period closes before every ended staking period has accrued.
- The engine never defers an activation, the taking of a turn, or the rejection of a benchmark
  snapshot. A benchmark snapshot that applies reports its outcome together with the deferral.
- The notes' terms set a multiplier, k. New claims, with the coupon that the subscriber's holding
  has accrued, stay within k times the junior equity. The junior equity is counted in full from the
  liquidity floor up. Below the floor, it counts only as far as house capital given with no claim
  since the notes started covers it.
- An account with a redemption queued cannot subscribe. No subscription is therefore paid out
  without its own notice.
- A redemption is paid in ticket order, no earlier than the redemption notice that applied when it
  was asked for. It is paid at a note's value when it is paid, and only from house cash.
- A redemption that falls due while house cash cannot pay it waits, with the queue behind it. It
  keeps the coupon that it earns while it waits.
- A payment takes the claim as last accrued, and accrues no further coupon, as a note's value counts
  every other claim as last accrued. Holders redeeming together are therefore paid pro rata.
- Only a passed normal vote sets the terms after genesis. The operator's own commands, the trading
  server's own commands and the fast path are rejected in every state. Each term stays within limits
  that the protocol version fixes.
- While notes are outstanding, a change worse for holders waits out the current cut notice, which is
  always longer than the redemption notice. It also waits until the last queued redemption is due. A
  holder who asks to redeem when the vote applies is therefore due before the change of terms takes
  effect.
- Each holding is a position in the state tree, at entry 0, in a market marked at a note's value.
  The vault's exit therefore pays it from the exit's root, as it pays any position.
- No market can be listed at that market's id. None of these paths reads the notes:
  - pricing, margin and close-outs;
  - exposure and financing;
  - toxicity and volume;
  - corporate actions.
- `engine carry` rejects a log in which any notes are held, so a move to a new vault cannot lose
  them.

Known limits:

- Seniority rests on the junior equity, which the daily distributions hold near the liquidity floor.
  Once a loss takes it, the notes take the next loss. At launch the junior equity starts at zero,
  which is why the notes open only at the floor or on donated capital.
- The coupon accrues whether or not the house earns. Through a quiet stretch, it can hold the junior
  equity below the floor, and so hold every distribution back, for a long time.
- Stakers, through the members they elect, vote on the coupon that they pay. The cut notice is the
  holders' only protection against a vote that lowers it.
- A redemption is paid at a note's value on the marks of the command that pays it. A redemption that
  falls due while the notes are written down, however briefly, takes that value, and the claim that
  it names is gone.
- A run of redemptions is paid in ticket order as house cash allows. While house cash is short,
  every holder behind the first unpaid redemption waits, however small its own redemption is.
- The exit pays a holding from the client pool, beside every client's equity, at the value in the
  exit's root. When the vault holds less than the root's claims, the holding shares the shortfall in
  proportion with clients, rather than ranking after them.
- An account's notes count in the exit's claim for the account. They therefore cover its own unpaid
  trading losses there, though the engine does not count them as margin.
- The holding's position counts in the account leaf's `openPositions`, as a market leaf at the
  notes' id does in the root. A path that read either as a tradable market would misread the
  account. The engine reads the notes only through their own state.

## The move to a new vault

A deployment can move to a new vault and start a new log. The new log's genesis carries these values
from the old log's final checkpoint:

- each account's MONKEY entitlement;
- the emission schedule, with its totals;
- every bug bounty award.

The genesis carries no stake. It records the point to which the old log had mirrored the staking
contract, and the old log's total staked. The new log then mirrors the kept staking contract's own
events again, from its deployment to that point, as it mirrors any events.

Only the trading server sequences a carried genesis, in its genesis. It does so after staking is
initialised, and before anything is credited, staked, entitled or awarded. These are not carried:

- distributions and balances;
- positions and orders;
- approvals and deposits.

Each carried award owes its whole amount.

### Proofs and completeness

The engine proves every carried value against the old log's checkpoint root, which the genesis
names. A host or a configuration author therefore cannot alter a value.

The old log's remaining state is proven against the same root. It must record the old vault and its
chain as its client authentication, and the carried sequence number as its last instruction. It
must be at protocol V90 or later, with rotation's switch off.

The engine checks that the carried sets are complete. The entitlements must sum to the old log's
total entitled. The awards must run from id 0 to an id at which the root proves no award. Every
value is at least zero, and every account is carried at most once. No account with a positive
entitlement can therefore be left out.

A part that fails any check is rejected. The trading server will not serve a log whose genesis
holds a rejected part.

### The stakes mirrored again

While the stakes are mirrored again, these hold:

- the new log's mirror reads only the staking contract's events, names no turn, and goes no further
  than the old log's point;
- no registry, schedule, vote or fault event mirrors, as those blocks hold the old log's history;
- no staking period closes.

The mirror reaches the old log's point only at its block hash, and only with the stakes summing to
the old log's total staked. The old log's stakes come from those same events, in the same order. The
new log then holds the old log's stake set, which `--carry-source` checks account by account.

The stakes add nothing to the carry. No number of stakers, including stakes of one unit, can
therefore make a source impossible to carry. The carry file is limited to 1 GiB, about 700,000
entitlements with their proofs.

The genesis spreads over log segments that a member fetches whole. An archive reader takes a range
of that size beside the range's other entries, as the archive's range that holds the genesis may
hold all of it.

### The first start

At its first start, before its genesis, the trading server reads the chain at a `finalized` block,
through the custody providers. It carries only from the old vault's latest checkpoint, and only once
all of these hold:

- the old vault's signing key is retired;
- the registry follows the new vault;
- rotation's switch is off;
- the registry's current operator has the configured operator key;
- `MonkeyMinter` follows the new vault.

The configured registry must be the one that the old vault reads. The configured staking contract
must be the one that the registry records as the one it deployed, whose events the old log mirrored.
`MonkeyMinter` must mint the token that that contract holds.

A configuration author therefore cannot carry from an older root of the old vault, nor continue the
carried stakes on another staking contract. The carried emission schedule must have the reward
period budget and start with which `MonkeyMinter` was deployed.

### Emissions and the scan

`MonkeyMinter` keeps one count of the MONKEY that each account has claimed across every vault that
it has followed. An account can therefore claim from the new vault only what its carried entitlement
adds to what it has claimed already.

No reward period before the new log's first instruction after its genesis allocates MONKEY. The
first instruction past the carried reward period closes that period with no weight. It also cancels
every later reward period up to its own.

The old log mirrored every staking and registry event up to the carried point. The new log mirrors
none of the registry, schedule, vote or fault proof events there, whose references it does not hold.
Mirroring one of them again would apply it twice.

Once the stakes are mirrored again, the trading server's scan continues above that point. When the
old log held no stake, the scan continues above that point from the genesis. The engine rejects a
staking, registry, schedule, vote or fault proof event from a block at or below that point. It also
rejects a completed scan there.

### Replaying a carried log

Replaying the new log alone verifies these things:

- every carried value is in the logged root;
- the root is the state after the logged sequence number of a log whose custody was the logged
  vault;
- the carried sets are complete;
- the stakes mirrored again sum to the old log's total staked at its point.

`engine replay --carry-source` also replays the old log to the carried sequence number. It requires
the old log's signed checkpoint there to hold the carried root. It requires the carried state, and
the stake set that the new log holds once its stakes are mirrored again, to equal the old log's
state there.

Known limits:

- A replay cannot tell that the carried root is the old vault's final accepted checkpoint. That is a
  fact about the chain, which the trading server reads at its first start.
- `--carry-source` ties the root to the old log's signed checkpoint at the carried sequence number.
  A verifier compares it with the old vault's `checkpointRoots` there, and its `latestSeq`.
- The old log must stay published for good. Without it, a replayer can check the carried values
  against the logged root, but cannot tie that root to the old log's history.
- A carry loses the old log's open reward period. The tooling rejects an old log whose open reward
  period has results, and the old log is frozen before its final checkpoint. The engine cannot check
  that the period was empty, because the period's results are not carried.
- A carry loses any award vote that passed in the old log and has not applied. It also loses any
  distribution that the old vault has not paid, and the old log's cap on award payments. The old
  vault's exit pays its unpaid distributions in its own currency.
- No standby can be promoted from the old log's last drawn turn until a rotation set adopted after
  the move has waited out its seven-day notice in the new log. Only the timelock's install fallback
  can replace a failed operator in that time.
- The old log's schedule and vote contract stay on chain. Once rotation is on, anyone can draw turns
  on that schedule, and its rotation set can vote there. The new log mirrors neither.
- A log carried under protocol V90 or V91 has the engine's rejection only once it activates V92. The
  rejection then applies from the point that its own scan has completed, as the
  [version list](../crates/core/src/protocol/versions.rs) describes.
- The stakes mirrored again rest on the custody providers' quorum, as every mirrored event does. The
  new log reads them from the staking contract's deployment block, which its configuration names.
  The first window checks that the contract has no code before that block.
- A window that still misses an event leaves the stakes short of the old log's total. The mirror
  then never reaches the old log's point, and no staking period closes. Such a log must be abandoned
  before anything is deposited to it.
- Every one-unit stake stays in the new log's state, and is mirrored again into its first segments,
  at the cost of the gas that staked it.

## The enclave and its keys

The trading server runs inside an SEV-SNP enclave built from a reproducible image. The enclave's
attestation report binds four values:

- the enclave's signing address;
- the id of its ML-DSA-65 key;
- the SHA-256 hash of its configuration file;
- the hash of its TLS key.

An attestation report produced for a peer is also called a quote. `engine verify-attestation`, and
the browser build of the same code, check a report against a release manifest. They check these
parts of it:

- its certificate chain;
- its measurement and policy;
- its CPU model and firmware versions;
- its configuration.

### CPU models and firmware

AMD numbers each firmware and microcode security version per CPU model. A release manifest therefore
lists each CPU model that it accepts, with the lowest versions that it takes from that model. A
report's versions are compared with its own model's only.

A report names its model in three ways, and all three must agree with one entry:

- its CPUID family, model and stepping, which reports carry from version 3, so a version 2 report is
  rejected;
- the product name of its VCEK, the chip-specific key that signs its reports;
- the product line for which the AMD root and intermediate above that VCEK are named.

`--processor` and `tee.processor` must name that product line too. The launch release accepts Siena
(EPYC 8004) alone. Accepting another model takes a new release, with that model's own minimum.

### Sealed keys

The enclave's keys are sealed on the host's disk under a key that the SEV-SNP firmware derives. The
firmware derives it from the chip, the launch measurement, the guest policy and the committed
firmware versions. The configuration's hash is bound to the ciphertext. Neither the host nor another
release can open the keys, including the same code under another configuration.

A trading server opens or seals its keys only while the vault names its release as the current
release. It does so only in the vault's current generation of that release, which every change of
the current release raises.

The trading server reads the current release at custody finality. From a daily turn's boundary, it
instead reads the turn that the finalised schedule names at trusted time. Keys are sealed or handed
over only once that generation has taken the change into account. A release that the timelock has
superseded therefore never signs again from its old sealed file, even if it is named again later.

### Handing the keys over

The keys move to a new release only after the vault names it. They move only after each release
attests the other, over a challenge fresh to the connection.

Neither the keys nor the delivered secrets go to an enclave of that release unless its request
carries the signature of the standby key that it sealed. That key must be the successor's promotable
key, or an admission must name it, as [elections and daily turns](#elections-and-daily-turns)
describes. The key that answers for the successor signs the admission. That key is one of these:

- for a turn's member, the turn's admin key;
- while rotation is on and no turn names the operator, the admin key of the operator that the
  registry names, read through the custody quorum;
- while rotation is off, the operator key that the holder's log holds.

An enclave takes a peer's quote, in a handover, a standby key's vouch or a log check, only from a
CPU model that its attested configuration's `[[tee.cpu_models]]` lists. Those are the release
manifest's entries. It holds the peer to that model's own minimum, never to its own platform's
versions.

A trading server raises the Critical `cpu_model_unlisted` when its own processor is not in its
configuration's list of CPU models, `[[tee.cpu_models]]`. The operator's tool holds an enclave
receiving secrets to the release manifest's entries the same way.

The keys travel encrypted to the new release's attested one-time key. The new release takes them
only if the vault already names their signing key.

The encryption is HPKE with the X-Wing KEM, which combines X25519 with the post-quantum ML-KEM-768.
A recorded handover therefore stays private unless both are broken. Every handover challenge and
request, and every delivery offer, names the KEM.

A successor or an `engine admin` from before X-Wing cannot read the challenge or offer of a release
with it. The successor stops before it sends a request, and the tool stops before it encrypts
anything.

A holder with X-Wing rejects a request that names no KEM. Only a connection altered after its
challenge carries such a request. The operator's tool with X-Wing rejects an enclave from before it,
naming both formats.

A release that has stopped in order to hand over its keys serves new releases until one confirms. A
trading server whose key the vault does not name as its signing key signs nothing, and serves only
its attestation.

### The handover endpoint

The handover endpoint is public. The holder therefore sends each connection its challenge at once,
and serves the requests one at a time. One address holds at most two of its 64 connections. A
connection that sends no request within five seconds of its challenge is dropped.

A new connection may come from a source address that already holds its two connections. The holder
then drops the older of those two that has not yet sent its request. That frees the place that the
new connection needs, even when every place is taken. When every place is taken and the address has
a place left, the holder drops the oldest connection that has not yet sent its request. Either way,
it then admits the new one.

The new release fetches the vendor collateral for its quote before it connects. Its request
therefore follows the challenge after only the time that producing one quote takes. The delivery
listener holds connections the same way, and produces quotes for at most eight of them at once.

The holder reads what names a successor's release in two ways before it stops. Its checkpoint
endpoint, a single provider, reads one of two things at the endpoint's finalized block:

- from a daily turn's boundary, the turn that the finalised schedule names there, with the
  registered release and admin key of the turn's member;
- while no such turn applies, the vault's current release, its generation, and whether the vault has
  folded that release into its generation. A fold gives the release a new generation number, which
  `setCurrentRelease` or `syncRelease` does.

A strict majority of the custody providers must then read the same at that block. They must name the
block by the same hash, and hold it final. Any difference rejects the request, and raises the
Warning `checkpoint_endpoint_disagrees`. Sequencing goes on.

While the custody providers' latest agreed block shows a turn naming the operator, that read fixes
the successor's release itself, and the endpoint can only reject the request.

At the endpoint's block, the custody providers also read the registry's rotation switch and the
operator that it names. These decide which key answers for a successor that no turn names. The
delivered secrets move only once the endpoint and the custody providers each read the registry's
rotation switch off, both at the finalized block and at the latest.

### Delivered secrets

The trading server's credentials reach it only encrypted to a one-time X-Wing key. The key's quote
proves that an enclave of the release holds it. The credentials are these:

- its RPC provider keys;
- its market-data vendor keys and key pairs;
- its screening source key;
- the seed relayer's Ethereum provider and beacon node URLs;
- its alert webhook URLs.

The operator's tool checks the quote against the release manifest before it encrypts the bundle. The
bundle must carry the signature of the current operator key. For an operator with an ML-DSA-65 key
id, that is both halves of its pair, and a bundle signed with ECDSA alone is rejected. A bundle
moved to a new release is held to the operator that the new release's configuration names, in the
same way.

The attested configuration names which secret each field reads, and fixes each RPC provider's
origin. A bundle, even one signed by a stolen operator key, can therefore change a provider's key,
but never which provider credits deposits. Secrets are sealed per release. A recorded delivery does
not decrypt on a later connection, and an election moves none of them.

Known limits:

- A release with X-Wing takes the keys under DHKEM(X25519) in one handover only. That handover is
  from a running release without X-Wing. It takes the keys and the delivered secrets in that
  release's format, and raises the Warning `handover_classical_kem`.
- A quantum computer that recorded that classical handover could read the keys and the delivered
  secrets in it. The keys are classical keys, which it reads from their public halves anyway. The
  delivered secrets are rotated after that handover.
- X-Wing comes from the `hpke` crate over RustCrypto's `x-wing` and `ml-kem`. None of these has had
  a paid or independent audit.
- The `x-wing` crate describes itself as implementing draft-connolly-cfrg-xwing-kem-06. `hpke`'s
  README names draft-ietf-hpke-pq-04 and draft-connolly-cfrg-xwing-kem-10, and its X-Wing source
  cites draft-ietf-hpke-pq-03.
- The KEM's name, `0x647a`, stays the same across those drafts. A dependency update that changed
  X-Wing's bytes would therefore leave the releases on either side of it unable to hand over.
- A vector recorded from this build pins X-Wing's bytes in a test. A change to those bytes needs new
  tags, and a new KEM named in every message.
- The hardware quotes exchanged in a handover, and the delivery of secrets to an enclave, are built
  to the firmware's guest interface, but have not yet run on SEV-SNP hardware. The SEV-SNP sealing
  key and the image's Secure TSC launch have run on one test host, an AMD EPYC 8224P.
- A release sets its firmware floor only as a minimum of the reported firmware versions for each CPU
  model. The verifier reads a report's mitigation vectors, which record the vulnerability fixes that
  the host has had the firmware verify, but requires none. A fix that needs that host step, rather
  than a newer firmware version, is therefore not enforced.
- Each CPU model's floor is only as current as the release that sets it. A fix that AMD ships after
  the release, with a higher version for the model, is enforced only by a new release with a higher
  floor.
- An enclave holds a peer to the CPU model's floor in the release, not to its own platform's
  versions. A peer of the same
  model whose firmware is behind the holder's, but at or above the floor, is therefore admitted.
- The configuration and the release manifest carry the CPU model table separately, because the
  manifest cannot name the configuration whose hash it lists. If they differ, a verifier and an
  enclave take quotes from different CPU models, or at different floors. The release process
  therefore keeps them equal.
- AMD has not published the layout of version 4 of the attestation report. The verifier reads it
  with version 3's layout, which is an assumption.
- Version 4 might place bytes that the host or guest chooses at an offset that the verifier reads,
  such as the measurement. Those bytes are `HOST_DATA`, `REPORT_DATA`, and the ID block's
  `FAMILY_ID` and `IMAGE_ID`. Whoever chose them could then satisfy the comparison with the release
  manifest.
- The verifier does not check that version 4 keeps those bytes away from the offsets that it reads.
  The mitigation vectors are read without comparison, so not every field that it reads must match
  the VCEK's certificate, the release manifest or the served bundle.
- The assumption rests on two facts. Public parsers read the version-4 reports that SEV firmware
  1.55.31 issues with version 3's layout. Every published revision has added fields only in space
  that version 3 reserved.
- With the mock enclave, the stand-in for the sealing key is derived from public values, so anyone
  can compute it.
- Two copies of the current release that the host runs from copies of one disk can both open the
  keys. The vault accepts one copy's checkpoint, and the other copy stops on the conflict. Until it
  stops, its signed API answers still verify.
- A release taking over the keys checks the running release's certificates against the host's clock.
  The vault's naming of the key limits this.
- Peers on many addresses can open new connections faster than a new release can produce a quote for
  each. They can then keep it from the keys, and from a delivery, for as long as they keep it up.
  Where the host's forwarding hides peers' addresses, so that the guest sees them all as one, a
  single peer can.
- A superseded release rejects its own sealed copy only by reading the vault's current release
  through the checkpoint RPC endpoint, which the trading server trusts for the vault's state.
- A superseded release that is still running keeps signing until it hands over its keys, and raises
  `release_superseded`. A flaw in a release that has already run still needs a signing-key rotation.
- A holder admits a skip's member, and hands it the keys, before the skip is final. It does so from
  the latest block that the custody quorum agrees on, as
  [liveness and promotion](#liveness-and-promotion) describes.
- A holder whose checkpoint endpoint disagrees with the custody providers, or runs more than a
  minute ahead of their finality, keeps its keys and its secrets until they agree. A faulty endpoint
  can therefore stall a handover. A strict majority of the custody providers is trusted for what it
  reads, as it is for deposits.
- A host that restores an older sealed file of delivered secrets gets the older bundle, whose
  version the enclave's attested status shows. Nothing limits such a restore more tightly, so the
  operator revokes a rotated credential at its provider.
- Until the log is recovered, the current operator key for a delivery is the one that the attested
  configuration names. That can be a key from which the log has since rotated away. Once the trading
  server serves, it is the key that the log records.
- While the registry elects operators, each trading server takes bundles only from its own
  configured key. The same holds under daily turns until an installation ends them, whether or not
  rotation is still on then.
- The image's kernel takes input from the host that the launch measurement does not cover, and does
  not limit it. That input is the following:
  - the data disk's filesystem;
  - the ACPI tables;
  - the emulated devices;
  - the network configuration.
- The trading server relays the vendor's certificate chain and revocation list for verifiers that
  cannot reach the vendor. A verifier pins the vendor's root certificates itself. A host that blocks
  the trading server's fetches delays a revocation until the served list's `nextUpdate`.

## The enclave's clock

Every limit on time rests on the rate of the enclave's monotonic clock. So do the Roughtime round
trips that place trusted time and, with them, `time.max_drift`. The enclave image launches with
Secure TSC.

The guest's timestamp counter is the processor's, scaled to the frequency that the host requests at
launch. The SEV-SNP firmware sets the scaling factor, and the host cannot change it afterwards. The
guest kernel reads that frequency from the hardware.

- The trading server will not start when the hardware reports the guest counter's frequency as
  below 1000 MHz. Below that, the firmware has rounded the host's request below the unit in which
  the hardware counts, and the kernel calibrates against clocks that the host emulates. At 1000 MHz
  or more, the whole-megahertz reading differs from the true frequency by at most 0.1%.
- The launch measurement covers the Secure TSC setting. A verifier rejects a release whose stated
  `guest_features` lack it. The launch digest, which anyone can reproduce by rebuilding
  `measurement.json`, ties that statement to the launch.
- The kernel keeps time on that counter, and kvm-clock, whose scale the host writes, is turned off.
  Nothing that the host supplies after boot can mark the counter unstable, because the kernel has no
  frequency scaling and no ACPI processor driver.
- A trading server with real attestation will not start when the host has had the kernel mark the
  counter unstable at boot. That would move the kernel to a clock that the host emulates.

### The trading server's clock

The trading server does not take its time from the guest's wall clock. The host sets that clock at
boot, and it runs at whatever rate the kernel's frequency gives.

Once its first trusted time sample arrives, the trading server's clock is monotonic time moved onto
true time by the signed Roughtime samples. Inside the enclave, the trading server sets the wall
clock to that clock whenever the two are more than 100 milliseconds apart. It checks this at each
sample, and every 10 seconds between them.

- The first sample sets the clock. Otherwise, the clock never steps or runs backwards, except after
  a gap in samples.
- The clock runs at a rate fitted across the last three hours of samples, within 0.5% of monotonic
  time's rate.
- The discipline places true time, at each sample, within the whole second that the sample's
  Roughtime reading names. It considers every course of true time through those seconds whose rate
  stays within 0.5% of monotonic time's. The last 30 minutes of samples therefore allow only a range
  of current times. This model is apart from each sample's own uncertainty, which `time.max_drift`
  limits.
- The clock slews, at no more than 0.25%, towards the times that lie within half a second of every
  time in that range.
- A sample that puts true time more than `time.max_drift` from the clock does not move it, and
  sequencing halts with `clock_drift`.
- A round makes a sample only if its replies agree on an interval at least a second narrower than
  `time.max_drift`. A clock within a second of true time therefore passes every sample. A host that
  delays replies enough to make the interval wider than that gets no sample. Sequencing then halts
  only after the 60-second grace.
- After a gap longer than the 60-second grace, sequencing has halted. The limit then widens by 1.25%
  of the time since the clock last took a sample. That is as far as the clock's projection can have
  drifted. Monotonic time runs within 0.5% of true time's rate, the fitted rate adds up to as much
  again, and the slew adds 0.25%.
- A sample within the widened limit sets the clock, so an honest outage recovers without a restart.
  A sample beyond it halts sequencing.
- The host cannot forge a sample. By delaying replies, it can move the clock within the samples'
  uncertainty.
- While samples keep arriving, the host can steer both the fitted rate and the slew. The clock then
  runs at most 0.75% faster or slower than monotonic time. Monotonic time, on which the limits above
  rest, is not disciplined by the network.

[The enclave guest](enclave.md#the-guests-clock) describes the guest's clock in full.

Known limits:

- These steps have run on one SEV-SNP host, an AMD EPYC 8224P, where every guest launched with
  Secure TSC. The trading server's rejection of an unprotected clock has therefore not been seen on
  SEV-SNP hardware.
- On that host, the guest kernel's TSC frequency is 0.2% below the frequency at which the guest's
  counter runs. Monotonic time therefore runs 0.2% fast, past the 0.1% that the frequency check
  limits. Every limit kept in monotonic time therefore runs out 0.2% sooner in true time there.
- Roughtime readings carry whole seconds, which the servers round down. The clock is slewed towards
  times within the newest sample's second, and within half a second of every time that the samples
  agree on.
- A host that delays replies more one way than the other moves those seconds, and the clock with
  them, by up to half the delay.
- A host that has moved the clock this way can then delay replies the other way. A later sample can
  then place true time more than `time.max_drift` from the clock, and sequencing halts with
  `clock_drift`. The halt is real, but its alert names the clock, not the delays. Dropping replies
  halts sequencing just as well.
- With honest servers whose replies take as long in each direction, the clock settles within 50
  milliseconds of true time once rounds started at different fractions of a second agree. It settles
  within an hour of its first sample. After a gap shorter than the three hours across which the rate
  is fitted, it settles in ten minutes.
- After a longer gap, which loses the fitted rate, the clock settles in half an hour. Until it
  settles, the clock is within about half a second of true time.
- The half-second limit does not hold for a guest whose clock runs more than 0.25% off true time's
  rate. Such a guest drifts faster than the slew corrects, until five minutes of samples fit its
  rate, at the start and after a gap that lost the fitted rate. It drifts by up to about a second
  and a half on a guest 0.5% off.

## Public certificates

With `[api.tls.acme]`, a public certificate authority (CA) certifies the enclave's attested TLS key
for the API's domain. A browser can therefore trust the API without checking the attestation. The
trading server answers the CA's TLS-ALPN-01 validation itself.

`engine ct-watch` runs outside the enclave. It raises the Critical alert `unattested_certificate`
for a certificate for the domain whose key no verified attestation names.

The X25519MLKEM768 key exchange combines X25519 with the post-quantum ML-KEM-768. A recorded session
therefore stays private unless both are broken.

- The trading server's API takes it from any client that lists it, in whatever order the client
  lists its groups.
- On every connection that the trading server makes, it offers X25519MLKEM768 first, and the other
  side chooses.
- These offer nothing else, so they reject a peer without ML-KEM in a trading server's place:
  - `engine admin`;
  - `engine ct-watch`'s reads of the trading server;
  - every link between trading servers. These links are a standby's or member's follow of the
    operator's stream, its standby-key vouch request, and its archive and daily-snapshot reads from
    a trading server. They also include a successor's copy of its predecessor's log, and a promoted
    member's fetch of missing commands.
- Archive reads from a mirror or from the bucket, which third parties serve, offer X25519MLKEM768
  first and accept a classical exchange.
- So do the command line's reads of an archive's or a snapshot directory's URL (`--log`,
  `--snapshots`), which may name a mirror. What they serve is checked against listings, signatures
  and the vault's root either way.

Known limits:

- A browser that does not check the attestation also trusts any other certificate that a CA issues
  for the domain. The host can obtain one for a key outside the enclave, by answering the CA's
  TLS-ALPN-01 validation on the port that it forwards. So can whoever controls the domain's DNS.
- The domain's CAA record narrows issuance to one CA and to TLS-ALPN-01. With sealed keys,
  `accounturi` records narrow it further, to the ACME accounts that the enclaves hold.
- Those accounts are the account sealed with the turn's keys and, with rotation on, the account
  sealed with each member's standby key. A host that deletes the sealed keys forces new ones, which
  the vault must register.
- `engine ct-watch` learns a key only from a verified attestation of an enclave that its
  `node.enclaves` names. Those are the vault's signing key, and the standby keys that a promotion
  can make the signing key.
- A new signing key, or a promotion to a key that the list leaves out, raises
  `attestation_unverified` until the list names it. Its certificates raise `unattested_certificate`
  past the grace period.
- `engine ct-watch` raises its alert only once a Certificate Transparency log that it follows shows
  the certificate. It raises it only after a grace period, ten minutes by default, in which no
  verified attestation has named the key.
- `engine ct-watch` must be running before the first such certificate is issued. The exception is a
  watcher configured with a `start_index` that reads back far enough.
- It checks the signatures on tree heads, but not consistency or inclusion proofs. A log that shows
  different views to different clients can therefore hide a certificate from it. It sees only the
  logs that it follows.
- A peer that does not choose ML-KEM gets X25519, P-256 or P-384, which a quantum computer could
  break to read a recorded session. That covers a browser without ML-KEM. It also covers a venue,
  provider, mirror or bucket whose server prefers a classical group.
- Each venue connection's log line names the key exchange on which it agreed.
- A trading server on a release with hybrid TLS will not follow one on a release without it, vouch
  with it, or read its archive. One on a release without hybrid TLS still follows one on a release
  with it, since the API serves a client without ML-KEM.
- A release that brings hybrid TLS in therefore goes to the current operator first, then to every
  member and standby.
- A CA's TLS-ALPN-01 validation of the API's domain gets the group that the CA's validator prefers.
- The trading server's own TLS key and its certificates are ECDSA, as the web PKI issues them. A
  third party's are whatever its CA issued. Only the key exchange is post-quantum.

## Post-quantum cryptography

A quantum computer that could break elliptic-curve cryptography could forge an ECDSA signature from
its signing key's public key. It could also read a recorded session whose key exchange is classical.
Where the trading server controls both ends, it pairs each classical scheme with a post-quantum one,
and the pair holds while either half holds.

### Key exchange

TLS uses X25519MLKEM768, as [public certificates](#public-certificates) describes. The handover of
the enclave's keys, and the delivery of its secrets, use HPKE with X-Wing, as
[the enclave and its keys](#the-enclave-and-its-keys) describes. A client wraps its requests to the
enclave's attested X-Wing key, and the enclave wraps each answer to the client's own X-Wing key, as
[wrapped requests](#wrapped-requests) describes.

### The enclave's identity

The enclave holds an ML-DSA-65 key (FIPS 204) beside its secp256k1 key. It generates the key inside
the enclave, seals it beside the secp256k1 key, and hands both over together. The key therefore
stays the same across restarts and upgrades, with two exceptions:

- the first upgrade from a release without one generates the key in the successor;
- a promotion installs the promoted standby key's own key.

The seed travels only under X-Wing. Keys that arrive over the one handover that a release takes
under DHKEM(X25519), from a release from before X-Wing, carry none. A successor rejects any keys
that do.

A holder names its keys' format in its challenge. A successor that cannot read the seed therefore
stops before it asks. Before it stops, the holder rejects a request that names no format, or that
names it outside what the successor's quote binds.

The attestation binds the key's PQ key id, the keccak-256 hash of its 1,952-byte public key.
`/v1/attestation` serves the public key.

The enclave's journal key is a third random secret, sealed and handed over with the other two. It
keys the chart history's row authentication, which therefore owes nothing to the secp256k1 key.

The enclave's X-Wing key is a fourth secret, sealed and handed over with the other three. The
attestation binds its key id. A successor that receives keys without one, from a release from before
the encryption key, generates one once as the keys arrive. A holder states its keys' format in its
challenge. A successor from before the encryption key therefore stops before it asks, and the holder
rejects a request for an earlier format before it stops.

### Signed answers

Every signed API response carries an ML-DSA-65 signature over the text `engine.hybrid.v1` and the
response's digest. It carries it beside its ECDSA signature over the digest.
`engine verify-response`, the `engine-wire` crate and the browser verifier check ECDSA first, then
ML-DSA under the attested key. They accept the response only when both verify.

The verifier requires the ML-DSA signature because the identity that it verified names the key,
never because the response carries one. A response whose ML-DSA signature is stripped is therefore
rejected.

### Signed stream frames

Every frame carries an ECDSA signature over its digest, which hashes the frame before it. A chain
point carries an ML-DSA-65 signature over the text `engine.hybrid.v1` and its digest. That signature
therefore covers every frame before it on the connection.

These frames are chain points:

- heartbeats;
- the server's `close` frame;
- a message frame, once a second, 128 frames or 64 KiB of messages have passed since the last point.

A message of 64 KiB or more goes alone, after a bare point over the frames before it.

`FrameVerifier` in `engine-wire`, the browser verifier and `engine verify-frames` show a frame once
its ECDSA signature verifies. They reject the connection in two cases:

- at a chain point whose ML-DSA signature fails;
- when the oldest unconfirmed frame waits longer than the heartbeat interval plus 2 seconds, on the
  verifier's own monotonic clock, or longer than 512 frames.

The server's heartbeat interval is at most 5 seconds, which a verifier that does not know the
interval assumes.

### A follower's key

A standby or rotation-set member that follows the operator's stream requires its chain points under
a key that it fixes itself. A standby takes the key whose id its `[standby] pq_key_id` names, from
the same verified attestation as its `enclave`.

A member takes the key that the operator's attestation binds, under two conditions. Its own enclave
must have verified the quote over the bundle, under its own provider, CPU models and guest policy.
The bundle must name the vault's signing key.

The release that the quote proves must also meet one of two conditions:

- it belongs, by the registry's `releaseOwner`, to the candidate that the registry names;
- it belongs to a candidate and has signed the newest log head. That is the key holder that a member
  follows while the turn's successor has not taken the keys, and the turn waits for its skip.

That head is one that the vault's current signing key signed, which a host without the key cannot
forge. It therefore names only the release that holds the keys.

A release belongs to a candidate only by the timelock's approval or installation, or by the
deployment, and it belongs to it for good. A release off which the named candidate has moved
therefore still passes.

That is safe because the bundle must name the vault's signing key. A release's code binds only its
own keys, so only an enclave that holds the signing enclave's keys produces such a bundle.

A member keeps each ML-DSA key that it has checked for the operator, together with the vault's
signing key and signer epoch at the time of that check. The signing enclave's keys move together at
a handover, so that ML-DSA key stays valid for them. The member reads the signer epoch each time
that it starts to follow an operator, and keeps the ML-DSA key across its own turns.

A member that hands the signing enclave's keys over then keeps the ML-DSA key that those keys carry.
It records that ML-DSA key against the enclave's signing address and the signer epoch that it reads
right after the handover. It does so only while the vault still names that enclave's signing
address. Its successor holds those keys, and its handover already checked the successor's quote. The
member therefore follows the successor at once, whether or not it held a key of that epoch before.

When that read fails, or names another signing key, the member checks the successor's quote in full
before following it.

At a new origin, as at each turn, the member follows at once if the origin presents the kept ML-DSA
key under the same signing key and signer epoch. It checks the origin's quote in the background,
under Warning `operator_quote_unverified` when that check fails. A turn therefore waits on no vendor
collateral.

A new epoch, or another key, is checked in full before anything is followed. A promotion makes a new
epoch, and so does a `setSigner` that installs the same address again.

### Messages between trading servers

Each message between trading servers is signed on both halves. The receiver takes the ML-DSA key
from what its own enclave verified, never from the message alone.

- A standby key holds an ML-DSA-65 key beside its secp256k1 key, sealed per release as
  `engine.sealed-standby.v2`. Its attestation binds the key's id.
- A successor's standby key signs its handover and secrets requests. The request's report data,
  which its quote binds, names the standby key and its ML-DSA key's id.
- The holder takes that id from the verified quote for a promotable standby key. For an admitted
  standby key, it takes the id from the admission, whose digest names it.
- The handed-over key signs the successor's confirmation and the holder's acknowledgement.
- The operator's enclave key signs each log-check question. A member verifies the question under the
  ML-DSA key that it keeps for the checkpoint's signing key. That is the key that its followers
  checked, or that the member handed over itself.
- The member's answer carries the member's quote, which binds the member's standby key, and that
  standby key's signature. The operator requires that standby key to be the member's promotable
  standby key wherever the schedule lists one. A strict majority of the custody providers reads the
  schedule at the vault's finalized block.
- A member's standby key signs its liveness statuses. The operator requires the ML-DSA half once its
  enclave has verified the attestation of that key, and from then on.
- Until then, the operator counts the status on the ECDSA key that the schedule lists, under Warning
  `standby_key_unattested`. Before the first verification, the operator also counts the ECDSA key
  while the member's vendor collateral does not answer. The operator's liveness therefore never
  waits on a member's collateral.
- A member keeps the latest attestation beside its sealed standby key. Its member link serves that
  attestation, or one quoted at its open, from its first answer.
- The operator asks a link that did not answer its attestation question again, with that link's
  first answered status. The outgoing operator's first status after a handover therefore counts on
  both halves.
- A member quotes that attestation afresh, with fresh collateral, in a task of its own beside the
  link. It does so once a turn, 15 minutes before each turn boundary, and a day before its
  collateral's revocation list lapses. Each turn's operator is therefore served an attestation that
  verifies.
- A quote taken within 30 minutes before a boundary serves for it. The member serves a fresh quote
  only once it verifies as a verifier checks it. It tries a failed quote again after 5 minutes, and
  keeps serving the last one.
- The task starts no quote within 5 minutes of a boundary, where the member may be taking its own
  turn. When the member takes its turn, it reuses the collateral that the quote fetched.
- A holder names the hybrid signatures in its challenge, which a successor without hybrid signatures
  cannot read. Before it stops, it rejects every request signed on ECDSA alone.
- The one exception is the handover from a release without hybrid signatures. A successor takes the
  keys and the secrets once from such a holder, on ECDSA alone, under Warning
  `handover_classical_signatures`.

### Checkpoints and withdrawal authorizations

The enclave signs each checkpoint that it posts to the vault, and each withdrawal authorization,
issued or reissued, on both halves. It signs ECDSA over the vault's digest, and ML-DSA-65 over the
text `engine.hybrid.v1` and the digest.

The vault records each signer epoch's pair, the enclave's address and its ML-DSA-65 key's id. It
takes a checkpoint, or pays a withdrawal, only when the ECDSA signature recovers the epoch's address
and then the ML-DSA signature verifies under the epoch's key.
[The vault's governance](#the-vaults-governance) describes the vault's side.

A trading server whose vault names its address with another key id serves only its attestation,
under `signer_unregistered`. It does the same for another address, until the timelock installs its
pair.

`engine replay --custody-config`, with the signing address's ML-DSA key from `--pq-key`, checks each
checkpoint's and authorization's ML-DSA half against the vault's epochs. It checks a checkpoint
against the epoch under which the vault recorded it. It rejects a half that fails or is missing, and
reports the newest checkpoint's verdict.

### Daily snapshots and recovery files

The enclave signs each daily snapshot, recovery cache, history head and catalog head on both halves.
The ECDSA half signs a digest under the file's own tag, which names the PQ key id of its ML-DSA-65
key. The ML-DSA-65 half signs the text `engine.hybrid.v1` and that digest.

Each file carries the ML-DSA-65 public key. A verifier takes it only as the key of an id that it
fixed before reading the file.

Four readers take a daily snapshot only under the pair that the vault records for its checkpoint:

- a start;
- a member's replica;
- a standby's copy;
- a handover successor's copy.

[The published log](#the-published-log) describes this. A trading server's start takes a recovery
file only under a `[snapshots]` pin, which names the pair.

`engine replay --snapshots --custody-config` checks each snapshot of the current format that a range
went on from, whatever key `--signer` names. It checks it against the epochs under which its
checkpoint may be signed, as it checks that checkpoint. It rejects one whose signature verifies
under none of them. It reports how many it verified, how many fell in an epoch with no ML-DSA key,
and how many were of an earlier format, which it does not check.

### The operator's admin key

Once the log records the id of the operator's ML-DSA-65 key, these carry an ML-DSA-65 signature
beside the ECDSA one:

- every administrative instruction;
- every secrets bundle that the operator delivers;
- every admission by the operator key that the log records.

Each is rejected without it, as
[trading rules and the operator's bounds](#trading-rules-and-the-operators-bounds) describes. The
operator keeps the ML-DSA-65 key outside the enclave, in a file encrypted with AES-256-GCM under a
key that scrypt derives from a passphrase.

### The published log's seals

Each command keeps its ECDSA seal. The signing key also covers the log with ML-DSA-65 signatures in
`pq` entries. A `pq` entry signs, under the text `engine.hybrid.v1`, the keccak-256 of these values:

- the text `engine.log.pq-seal.v1`;
- the chain id, the vault, and the signing key's address;
- the sequence number of the command that it covers;
- the command seal chain's link after that command;
- the cumulative command prefix after that command;
- the sequence number of the signing key's previous seal.

The prefix hashes every command, with its events and seal, since the log's start. One seal therefore
covers every command before it. The previous sequence number chains each signing key's seals, so a
seal that the host removes breaks the next.

The enclave signs the seals on a thread of its own. It writes one a second or more after the last,
while commands arrive. It writes one at the next second once the log goes quiet, and one before
every checkpoint entry. It also writes one before its log ends at a handover or a stop, whether the
stop first drains the work in progress or not.

Under flow, a seal that the thread signs is written after commands that the sequencer timestamped
meanwhile. At least every 5 seconds, a batch's end therefore asks for a seal over its last command.
It holds the commands timestamped while it signs, and appends them after it.

Prices are timestamped and applied throughout. Only the batches held wait for their sync, for about
a signing's time. The 5 seconds limit how far a log head, a member's confirmation and a promotion's
start trail the log under flow. That is well inside the heartbeat interval that the
[heartbeat rule](#the-heartbeat-rule) sets.

A `signer` entry carries the ML-DSA public key in each segment, before the signing key's first seal
there. The entries stand outside the command prefix. No seal, link or prefix that a client, a member
or the chain already holds therefore changes.

### What requires the log's seals

`engine replay`, the trading server's recovery, a member's replica and a standby each require the
seals of a signing address in one case. That case is when they hold an identity for that address
that names an ML-DSA key and comes from outside the log. These are the identities from outside the
log:

- a v2 attestation;
- the trading server's own key;
- `--pq-key`;
- a standby's `pq_key_id`;
- a member's attested key.

A `signer` entry gives only a candidate key. Under an expected id, it gives only a candidate with
that id. A replay adopts a candidate once a seal from its signing address's own run verifies under
it, and then drops that address's other candidates.

A candidate under which no seal verifies is never adopted, conflicts with no identity, and is never
counted as cover. Several candidates wait at once. A host may put a `signer` line where nothing
binds the log's lines. Such places are an archive's or a mirror's copy, the part of a log before the
enclave's first MAC, or a copy written under another signing key. Such a line blocks
no genuine key, and gives none of its own.

The replay state of a daily snapshot from which a replay goes on carries the ML-DSA key adopted for
each signing address, and the candidates waiting at its checkpoint. The adopted keys are held to the
identity expected. A snapshot that carries a signing address's last seal but not its ML-DSA key is
rejected, and the whole log replays.

From the signing key's first seal on, each of its runs of commands that ends before the log's end
must end on a seal. Its runs before its first seal are covered by that seal. A whole replay rejects
runs that no seal of their signing key ever covers. Stripping a seal or a `signer` entry is
therefore a rejection, never a downgrade.

`engine replay` prints "PQ-covered through seq N; M commands after it", where N is a sequence
number. It prints that the cover is unchecked when it was given no identity, or replayed the log in
ranges. It checks only each signing key's last seal in full, since the last covers every command
before it, unless `--every-seal` checks each.

### The enclave's own recovery

Each batch that the enclave writes ends with a `mac` entry, and a `mac` entry stands right before
each checkpoint entry. A MAC is HMAC-SHA256, truncated to 128 bits, under a key derived from the
journal key. It covers these values:

- the text `engine.journal.v1`;
- the chain id and the vault;
- the entry's own place in the log;
- the seal chain's link before it;
- the SHA-256 of the bytes of every line in a span, including each line break. The span starts at
  the `mac` line before the entry, including that line, or at the log's start. It ends at the line
  before the entry, whatever segment files the lines are in.

A MAC that verifies therefore binds every line since the MAC before it. That covers `signer`, `pq`,
`mac` and `withdrawal` lines, as well as commands and checkpoints. It also binds that earlier MAC's
own bytes, which bind the lines before it in turn.

The enclave makes a MAC over no lines only when its read of the log began after the last `mac` line
and found none. An example is a log from before the journal that the local window trimmed. That MAC
binds its place and link alone.

Before it replays its log, a start finds the last of its own MACs that verifies in the newest
segments. It cuts the complete entries after that MAC, such as a batch that a crash cut short, or a
tail that the host appended.

The start does not cut when one of three anchors names a later sequence number: the posted log head,
the vault's checkpoint, or a handover's final checkpoint. Nor does it cut when such a checkpoint is
among those entries. It then changes nothing, and rejects under Critical `log_tail_unauthenticated`.
It rejects the same way on a log that holds no MAC of its own, and no anchored checkpoint, in its
newest segments.

The sealed keys keep a handover's final checkpoint until a checkpoint of the successor's own follows
it. A restart before the successor's first MAC therefore still has that anchor.

A log with no MAC or seal of its own, but with such a checkpoint, is cut back to that checkpoint,
with a warning and no alert. An example is an earlier release's log whose checkpoint the vault
holds. The exception is when the posted log head names a later sequence number.

When that checkpoint was signed under another signing key, the MAC written right after it stays, as
every follower's copy of that signing key's log holds it. An example is a standby's
takeover copy on which a new key starts.

To find its own last MAC that verifies, the start scans forward from the earliest place in the
newest segments where the log's hash chains bind every command before it. That place is the log's
start, an anchored checkpoint, or one of the enclave's own seals over the command right before it.
The scan checks every MAC after that place, and keeps the last one that verifies.

The scan keeps only a MAC of the enclave's that verifies, never the place where it started. A seal
binds the commands before it, but not the lines since the MAC before it, which only the MAC after it
binds. A batch whose MAC is missing is therefore cut back to the MAC before it.

A run of the enclave's writes starts at a command that the enclave sealed, or at a checkpoint that
it signed. The run ends at the next command of another signing key. Every MAC in the run is the
enclave's own. A MAC in the run that does not verify therefore ends the scan there, and the start
keeps the last MAC before it that verified.

A checkpoint's signing key and signature stand outside the command prefix and the seal link. A
checkpoint naming another signing key therefore ends no run, because every signing key's first entry
after another's is a command.

The replay checks every MAC in those runs again. It checks them in the bytes that it reads itself,
and in every segment that it reads, including the segments before the place where the scan started.
It rejects under Critical `log_tail_unauthenticated` at the end of its read if a MAC does not
verify.

The replay requires that the log end at one of these:

- one of the enclave's MACs;
- an anchored checkpoint or, when it was signed under another signing key, the MAC right after it;
- the log's start.

A tail or a line that the host writes between the cut and the replay is therefore rejected too. The
replay also holds the enclave's own seals to its key, with each of its runs ending on one from its
first seal on. A start from a snapshot takes each signing key's last seal before it, and its key,
from the snapshot's replay state.

A promoted member's restart checks its copy the same way. Until its first command, it has written no
MAC there. The promotion therefore seals the end of the copy that it verified, with the keys that it
reseals. The end is the last entry of the verified copy. The promotion names it by its offset, the
seal link after it, and the SHA-256 of the copy's lines since the last `mac` line through that
entry.

The scan and the replay take the copy through that end as through a MAC of the enclave's own. They
hold every MAC after it to the enclave's key.

The end binds none of the outgoing signing key's `signer` entries or seals before the copy's last
MAC. The promotion therefore seals that signing key's checked identity with the keys too. Each
restart holds that signing key's entries and seals in the copy to it. A copy that ends on that
signing key's command must end on its clean seal.

### Log heads, confirmations and promotions

Each of these names only a command that has a clean seal:

- a posted log head;
- the newest head that the trading server has released, which the operator's liveness checks read;
- a member's confirmation.

This rule applies once the log shows that the signing address seals. It shows that once a seal from
that address verifies, or once an ML-DSA key for that address is adopted. A `signer` entry's
candidate key, or a seal that no key verified, does not count, because a host or a mirror can make
one.

A promotion goes on from the outgoing signing key's last such seal, which keeps every run end in the
log sealed. The promoted member cuts its copy back to it, dropping the failed operator's commands
after it. That is up to about 5 seconds of commands under flow, and about a second when the log is
quiet. The operator acknowledged those commands, and no member confirmed them.

The members and standbys holding those commands cut their copies back to the same seal when the
promoted member's log does not hold them. They then follow on. They never cut below the last such
seal that they took from the operator into memory, since the host may take seals out of a copy's
files. A copy whose files show an earlier seal raises an alert for the rollback.

The replaced operator's own trading server does not cut the commands that its keys sealed. It sets
its log aside as evidence, and raises `superseded_tail_set_aside`.

Handovers pass a turn's key from member to member. A member that held the key in an earlier turn
therefore cuts the tail quietly only when the copy shows that the tail was another member's. That is
shown when all of these hold:

- the copy's latest `TurnTaken`, the instruction with which a member takes a daily turn, names
  another member, under the tail's key;
- no promotion or skip of the turn to this member has been mirrored since;
- no later turn has begun by the tail's end.

A skip's mirror, and its member's own `TurnTaken`, reach the log only once the skip is final. A
member to which a skip passes a turn therefore writes a record of it beside the keys that it seals
for it, before its first command. A restart of that member uses the record to keep, as its own, a
tail that it wrote under that key in that turn.

A member also takes a tail as its own, and keeps it in the same way, in any of these cases:

- it cannot read the keys that its release sealed;
- it cannot read the signing key that sealed the tail;
- it cannot show that the tail was another member's.

The member reads only the keys that its own release sealed. A replaced operator that comes back
under another release therefore cuts its tail as any other member does, unrecorded.

A promoted member whose copy, once cut, does not read back to the seal is rejected under Critical
`promotion_start_refused`.

A promotion holds the outgoing signing key to the identity that its followers checked, never to what
the copy alone shows. Its ML-DSA key is always part of that identity. A copy holding a command of
that signing key, and none of its seals, is therefore rejected, since a host could strip them. A
`signer` entry is no seal.

With no key confirmed, the copy is built again under the key that a follower checked. A member seals
that key with its standby keys. A restart during the operator's outage, including the restart of its
own promotion, therefore still holds that key, until the vault's signer epoch moves past it to
another epoch.

A trading server that hands over its keys also seals their ML-DSA key with its standby keys before
it stops. It seals that key only while the vault still names the key's address as its signing key,
and it tries for at most 20 seconds. A restart right after the handover then holds that key, as if a
follower had checked it. A trading server whose seal failed holds no such key until it follows the
successor.

A restart that finds a sealed key reads the vault's signing key and signer epoch before it holds
that key again. It tries that read for at most 20 seconds.

The promoted trading server may hold neither a key that a follower checked nor the key that it
handed over. It then reads the vault's records of the signer epochs before the promotion, at most 64
of them. It looks for the latest epoch whose signing key is the last signing key in the copy. That
epoch's record names its address and the PQ key id of its ML-DSA key.

The copy's seals of that signing key verified under an ML-DSA key, and the server takes that key. It
takes the key only when its keccak-256 hash equals the recorded id, so no other key can stand in for
it. With no such key, the promotion is rejected under Critical `promotion_start_refused`.

The copy must also pass the checks that a whole replay of it would make. Each of the outgoing
signing key's runs must be covered by its seals, and the copy must end on the clean seal of its last
command. Otherwise the promotion is rejected the same way.

### Log heads and fault proofs

A log head's ML-DSA-65 signature signs its digest under the text `engine.hybrid.v1`. Its ECDSA
signature signs that digest bound to the ML-DSA signature's keccak-256. No relayer can therefore
post, relay or prove a real head with another ML-DSA signature.

`LogHeads` checks the ECDSA signature on every head, and stores the ML-DSA signature's keccak-256
with the head's digest. It checks the ML-DSA signature against the signer epoch's ML-DSA key, which
the vault records, only for these heads:

- a head that binds the epoch to an assignment;
- a head that latches an assignment;
- a head that changes the release from which the key holder is read;
- the epoch's first head signed since the start of a certain turn. That turn is the latest turn
  drawn while the registry named its own operator.

Anyone can verify any other head later (`verifyHead`) against the stored hash. Each verified head
becomes the epoch's verified head. That head names the key holder, and is the head that a promotion
or skip fixes. A head whose ML-DSA signature was never verified therefore moves neither.

A member's liveness caller verifies the newest head before it promotes, so the promotion fixes that
one. Every other head moves only the heartbeat clock, on its ECDSA signature.

`LogHeads` emits each head's ML-DSA signature in the head's log, whoever relayed the head, and
however. Off chain, the trading server checks each head's ML-DSA signature, read from that log. It
checks the signature before it freezes on the head. It also checks the signature before it rejects a
start below the head. Each member's liveness caller checks it before it records the head as one that
its copy has seen.

A head whose signature fails is never acted on, and raises the Critical alert `log_head_pq_invalid`.
`FaultProof` checks both signatures of both heads.

### Standby keys

A standby key is a pair, an address and an ML-DSA-65 key, which the member's enclave seals and
attests. The enclave that vouches for it holds the vault's signing key, or a standby key that the
schedule lists as promotable. The voucher checks the key's attestation, and rebuilds the blob of its
ML-DSA-65 key. It then signs with both halves a digest that names the key's address, its ML-DSA-65
key's id, and the code hashes of the blob's halves.

The schedule's registration checks both halves, ECDSA first, under the voucher's pair. That pair is
the vault's signer epoch's, or the promotable standby key's as its own registration recorded it. The
registration then stores the blob in the key store that the vault's verifier reads. The store must
record the vouched code hashes for the key.

Neither half of a vouch therefore pairs the address with another ML-DSA-65 key or blob. A promotion
installs the recorded pair as the vault's signing key in a new epoch. That epoch's checkpoints and
withdrawals need both halves, as every epoch's do. So do its log heads and fault proofs.

### Libraries

The enclave signs with AWS-LC, through `aws-lc-rs`, with hedged randomness. Every verifier runs
RustCrypto's `ml-dsa`, pinned to one version. The trading server, the command line and a browser
therefore reach the same verdict on the same bytes. Tests check that both libraries agree with a
third implementation, libcrux, on keys derived from a seed, and on accepted and rejected signatures.

Known limits:

- Every other signature that the enclave makes is ECDSA alone. Those are the checkpoints of a server
  with no vault to post them to. A quantum computer that recovered the enclave's secp256k1 key could
  forge each of them.
- A daily snapshot of format 3, which an earlier release wrote, carries ECDSA alone. A start passes
  it over. A trading server, a member or a copy that holds only such snapshots therefore replays its
  whole log until its first snapshot of the current format.
- A replay in ranges still reads such a snapshot, as it checks each range's state and replay state
  against the range before.
- `engine replay --custody-config` holds the ML-DSA key of the signing address from `--pq-key`, and
  the keys that the log's `signer` entries carry. An epoch's ML-DSA halves whose key neither gives
  are reported unchecked, not rejected. The vault checked them when it took them.
- On a log that records no ML-DSA-65 key id for the operator, the operator signs administrative
  instructions and secrets bundles with ECDSA alone. The engine follows the registry's pairs only
  once its configuration names the operator's key, from which it records one. A quantum computer
  that recovered such a key from its public key could forge what it signs.
- A quantum computer that recovered the enclave's secp256k1 key could post log heads that only move
  the heartbeat clock, which `LogHeads` takes on their ECDSA signature. It could keep an assignment
  beating. It could also overtake the honest heads, block the operator's posts, and force a
  promotion or the governance fallback.
- Such a head names no key holder, latches nothing, enters no fault proof, and is fixed by no
  promotion. Every trading server and member that reads it acts on nothing that it says. It risks
  liveness, never funds.
- A client may show a frame before a chain point confirms it. A follower's copy takes each entry as
  its frame's ECDSA signature verifies, since nothing waits for a point.
- A connection that ends, or fails, after its last chain point leaves the frames since then with
  verified ECDSA signatures, but with no ML-DSA confirmation. From an honest server, those are
  frames sent within a second, fewer than 128 and under 64 KiB of messages. That is because the
  server sends a bare point over its last frame before trusted time halts its frames.
- A client resumes after the newest log message that a point confirmed, and takes the rest again. A
  forged message that a cut connection left unconfirmed is therefore replaced or contradicted.
- A standby or member whose stream fails a chain point stops following it, but keeps the entries
  that it already took.
- The commands after a log's last `pq` seal are covered by ECDSA alone. That is about a second of
  them, as many as follow the signing of the last seal under sustained flow.
- The enclave's journal MACs keep a host that forges ECDSA from appending to the enclave's own log.
  Such a host can still roll back, at a restart, the tail that no anchor outside the log names, as
  it can on a log without seals.
- A journal MAC binds only the lines of the enclave's own runs of writes. Some lines are bound on
  disk by the commands' seals and links alone:
  - the lines of a log before its first MAC, as a release from before the journal wrote them;
  - the lines of a copy that another enclave wrote before this enclave took it at a promotion or a
    takeover. The exception is the lines since the copy's last MAC, which a promotion's sealed end
    binds;
  - the lines of an archive or a mirror.
- A `signer` line that a host puts there is a candidate key under which no seal verifies, so it is
  never adopted. A host may also replace a signing key's seals with its own, signed under its key.
  That key is then adopted for a signing key for which the replay holds no identity, as an audit
  given no identity takes it.
- Between a genuine `signer` line and its seal, a flood of keys evicts the genuine key, whatever the
  replayer expects. The flood is 64 or more candidate ML-DSA keys for one signing address, or
  `signer` lines for 64 or more distinct signing addresses.
- That happens only in a copy that no MAC of the enclave binds, such as an archive or mirror range,
  or a backfill. It is a rejection, never an acceptance.
- A standby expecting the operator by id rejects such a backfill under `standby_backfill_refused`,
  and falls back to the operator's own stream. An audit that expects nothing takes those seals as
  unchecked.
- A read of the log may begin at the checkpoint of a daily snapshot or a recovery cache. Its writer
  may have put no `mac` right before that checkpoint, as a release before those MACs did.
- If no segment within three before the read's starting checkpoint on the host holds a MAC, the read
  cannot know the lines that its first MAC binds. That happens after the local window removed them,
  or behind a batch longer than three segments.
- That first MAC then binds nothing that the read checks, so a line that the host puts between the
  checkpoint and it stands. The enclave's first MAC after such a start, on a log from before the
  journal, binds no lines either.
- A checkpoint with a `mac` right before it, in its segment, has none of this. A start from a daily
  snapshot whose replay state says that its writer put one there rejects a copy without it. A
  recovery cache's signed catalog boundary pins the bytes of the checkpoint's segment through it.
- A promotion drops up to about 5 seconds of the failed operator's acknowledged commands under flow,
  and about a second when the log is quiet. Those are the failed operator's commands after the last
  of its commands that has a clean seal. Its successor could not show that the operator's key
  covered them.
- A follower takes the tip of an operator on a release from before the seals as final, until that
  signing key's first seal. Such a log holds no seal to require. Its frames' chain points cover what
  the follower receives live.
- `engine replay --snapshots` checks each range's seals apart, and leaves the commands' cover
  unchecked across ranges. A range that ends before the log does requires no signing key's runs in
  it to be covered, since the seal that covers them may come in a later range.
- RustCrypto's `ml-dsa` has had no independent audit. Its two published advisories, a timing leak on
  the signing side and accepted repeated hint indices, were fixed before the pinned version.
- Because both signatures are required, a flaw that accepted a forged ML-DSA signature would still
  leave the ECDSA check. A flaw that rejected a valid one would reject genuine answers until a
  release replaced it. The static build of AWS-LC in the release image is outside its FIPS 140-3
  validated module.
- Attestation stays classical, and it is the root of every key transfer. The chip's VCEK signs the
  SEV-SNP report with ECDSA P-384, under AMD's RSA-4096 chain.
- A handover and a secret delivery give keys to whatever enclave a quote vouches for. Whoever could
  forge a VCEK signature could therefore present a one-time key of its own.
- Each handover request must also carry the signature of a standby key that the holder accepts. The
  holder takes that key's ML-DSA half from the request's quote, or from an admission that the admin
  key signs, not from the pair that the schedule registered.
- The admission is signed with ECDSA alone unless the admin key is the operator key of a log that
  records its ML-DSA-65 key id. A quantum computer that could forge the VCEK signature, and the
  standby key's or the admin key's ECDSA signature, would therefore receive the enclave's keys,
  including its ML-DSA key.
- A secret delivery binds no such key, so the same forgery would reveal the delivered secrets. The
  release manifest's format version and `engine-verify`'s report parser are where a post-quantum
  attestation chain would enter, once AMD offers one.
- A member's statuses count on its promotable standby key's ECDSA half alone until the operator has
  verified that key's attestation, as the Warning `standby_key_unattested` shows. The operator's
  trading server keeps a key that it verified across its turns, but not across a restart of its
  process.
- A log-check answer from a member with no promotable standby key rests on its quote alone.

### Parts that stay classical

These parts are outside the trading server's control, and stay classical until their owners move:

| What | Algorithm | How it moves |
| --- | --- | --- |
| Wallet signatures on requests: orders, withdrawals, declarations, notes, reissues, session-key registrations and revocations, sub-account and transfer requests | EIP-712 over secp256k1 | A protocol version adds a post-quantum scheme to a request's authorization once wallets sign with one, reading each account's key from an on-chain record. |
| Ethereum accounts: relayers, candidates, voters, stakers and deployers | secp256k1 transactions | With Ethereum's transactions. The trading server's code needs no change. |
| The timelock's multisig and the guardian | secp256k1 owners of a Safe | The timelock replaces the owners once the Safe accepts post-quantum signing keys. |
| USDC | None of the trading server's | None. |
| SEV-SNP attestation | ECDSA P-384 VCEK, RSA-4096 AMD roots | A new verifier path under a new release manifest format, once AMD ships a post-quantum chain. |
| Roughtime | Ed25519 | The server list is configuration. |
| Web PKI certificates, the ACME account and Certificate Transparency logs | ECDSA P-256 or RSA | A new certificate key type is a code change in a release. The ACME CA is configuration, and the key exchange is already hybrid. |
| RANDAO, beacon block roots and the Arbitrum bridge | BLS signatures, SSZ proofs and the bridge's address alias | None. They move with Ethereum and Arbitrum. |
| The console's WalletConnect transport | X25519 and Ed25519 | None. It moves with WalletConnect. |

The symmetric primitives, at the sizes that the trading server uses, are not affected. They are
these:

- AES-256-GCM for the sealed keys;
- ChaCha20-Poly1305;
- HMAC-SHA256;
- the keccak-256 and SHA-256 hash trees and chains.

## Elections and daily turns

The operator registry elects the operator, and the current operator is the one that the registry
currently names. Each admin key that the registry names is a pair: its secp256k1 address, and the PQ
key id of its ML-DSA-65 key.

### Registering an admin key pair

A candidate registers the pair only with both halves' signatures over one EIP-712 digest. The digest
names the candidate and the address. It also names the PQ key id, and the key's next authorisation
nonce. No ECDSA authorisation can therefore be paired with another ML-DSA-65 key.

The registry checks the ECDSA half first. It then checks the ML-DSA-65 half through the verifier
that the vault names (`Vault.pqVerifier`), which only the vault's timelock repoints. It rejects an
admin key, or an ML-DSA-65 key, that another candidate holds.

The timelock's `installOperator` and the deployment name a pair for which the timelock vouches, as
it vouches for the enclave key that it installs with `setSigner`.

### Elections

Under protocol version V111 and later, the admin key pair that signs the operator's instructions
follows the registry's elections. The engine mirrors the elections from finalised chain events.

While rotation is on, the vault's current release follows the current operator. An elected release
takes the enclave's keys and the log from the incumbent's enclave, from the election's effective
time.

The registry elects again only once the last election has taken effect. The engine may mirror an
election while the one before it still waits for the mirror to pass its effective time. The later
election then takes effect after the earlier one. The earlier winner's key signs from its own
effective time until the later winner's, however many elections a catch-up mirrors at once.

While rotation is on, an election may hand the key over, or name the current key. The trading server
then takes secret deliveries from its own operator's key only, whichever election is waiting. Its
handover alerts follow the first election that names another operator.

### Daily turns

Once the registry names a schedule, the operator rotates daily among the members of a rotation set.
Anyone can close an election period once it ends, and that call is an election close. An election
close adopts a rotation set, which takes effect seven days plus the finality margin later.

Each daily turn begins at a boundary at 22:30 UTC. The turn's draw deadline is one day before its
boundary. From the draw deadline until the boundary, anyone can draw the turn from the set that
applies at the draw deadline, with a seed relayed from Ethereum.

A turn's admin key signs from its boundary only when a set mirrored at least seven days earlier
names it. The seven days count from the first of the unbroken run of mirrored sets that named its
candidate with that key. Under protocol version V111 and later, those sets must name the same pair.

A set names each member's pair, and rejects a PQ key id named twice. The schedule's turn assignment
names its member's address alone, as its set adopted it. A turn therefore takes the PQ key id that
its set named beside that address. The two come from one adoption, and cannot disagree.

The registry pairs an admin key's address with the first ML-DSA-65 key with which it registers, for
good. A set therefore never draws a candidate that registered the address again under another
ML-DSA-65 key.

### Handing over at a boundary

From the boundary, the vault names the turn's release, in the generation that the schedule fixed,
without a transaction. Both enclaves of a handover accept the turn's member from the finalised
schedule once their trusted time reaches the boundary. From then on, the turn that the schedule
names is the only holding of the keys that either enclave accepts.

The incumbent hands over only a turn that its own log accepted. It may have stopped for a member
whose transfer never confirmed. It then hands over a turn only if the turns in its log at the stop
show that it will accept that turn, up to seven turns ahead. A host that holds back an enclave's
Roughtime replies can therefore delay a handover, but cannot bring it forward.

### The member's own enclave

The turn's release and assignment are public. An enclave that runs the member's release on any
SEV-SNP host therefore proves both. The holder therefore also requires the member's own enclave.

Every request must carry a signature by the requester's standby key over its report data. The report
data binds the connection's challenge, the one-time key to which the keys are encrypted, and the
assignment. The standby key is sealed in the requester's own enclave for its release, so another
enclave of the same release holds another key.

The holder takes the key as the member's only in two cases:

- The schedule lists it as the candidate's promotable key, at the custody quorum's latest agreed
  block. Only the candidate's account registers such a key.
- The schedule lists no promotable key for the candidate, and an admission names the key, with its
  ML-DSA-65 key's id, for the member's release. The turn's admin key signs the admission
  (`engine admin sign-admission`).

The candidate signs an admission before its first registration is included on chain. It also signs
one after its own release move voids the key, as in an upgrade in office, and after a promotion
consumes the key. A registered key ends every earlier admission's use.

A handover that no turn names binds the successor the same way:

- An election's handover before a schedule is named needs an admission by the admin key of the
  operator that the registry names, for the release that the registry names. The custody quorum
  reads both at the checkpoint endpoint's block.
- An upgrade while rotation is off, and its move of the delivered secrets, need an admission by the
  operator key that the incumbent's log holds as current. Once the log records its ML-DSA-65 key id,
  the admission is signed with both halves of its pair.

The host carries the admission to the successor, and can only withhold it, because it names a key
that no other enclave holds.

### Time in office

The schedule may name a holder again in a new generation, after a turn that nobody took. The holder
then seals its live keys in that generation on its sequencing thread, before it logs `TurnTaken`. No
copy is therefore sealed after it has stopped for a handover.

A member earns the operator's share from its enclave's `TurnTaken` to the end of its turn. An
incumbent past its turn earns nothing. A promoted member holds the office until the next turn
applies. The operator in office before the first turn earns nothing after that turn applies, at its
boundary or at its mirror, if that is later.

Known limits:

- Elections are mirrored from finalised events, so the incumbent's host can delay an elected key's
  takeover. Only the custody watcher's stall alerts limit that delay.
- Whoever can withhold every seed relay until a turn's draw deadline chooses between that turn's
  relayed seed and its fallback, as [the seed relay](#the-seed-relay) describes.
- A member's listing and admin key are read when the draw's transaction is included. A
  deregistration, or a withdrawal of approval, may be included within the draw window. The drawer
  can then choose the outcome by ordering the draw around it.
- A candidate's eligibility share is its share of the votes that an election close counts, which
  must reach a minimum for the candidate to join the set. An election close's eligibility share and
  quorum count only the votes for listed candidates. Stake that votes for no listed candidate
  therefore affects no election close.
- Votes for a listed candidate without a promotable standby key count towards the quorum's total.
  They are not part of the total from which a candidate's eligibility share is measured. Enough of
  them keep election closes below the quorum.
- An election close below the quorum adopts no one by votes. It keeps the latest set, less three
  kinds of member.
- An election close below the quorum drops a member no longer listed under its adopted keys, a
  member whose self-bond is below the minimum, and a member with no votes. It keeps the rest at
  weights no higher than their votes.
- An election close held below the quorum in this way adds no candidate. That lasts until the
  candidate without a promotable standby key holds one, or the votes move.
- An election close reads the votes at the moment it runs, so stake delegated only for one election
  close counts in full.
- Enough such stake behind one candidate can make the quorum for an election close that adopts that
  candidate by votes. That candidate is the whole set only if the stake also dilutes every other
  candidate below the eligibility share. Every turn drawn from that set then names that candidate.
- Nothing in the trading server draws turns. A turn that nobody draws leaves the member before it
  named.
- A turn drawn within a finality period of its boundary waits for finality. So does the handover
  after a promotion made within a finality period of the next boundary. The member keeps its copy of
  the log meanwhile.
- Turns are a day long. The `short-turns` feature, which makes a turn five minutes long and a set's
  notice one turn, is for development only. A `production` build does not compile with it.
- A production trading server will not mirror a schedule whose `turnLength()` is not a day.
- A host can stall a handover in three ways:
  - It can withhold a successor's admission.
  - It can delete the successor's sealed standby key, so that its enclave seals another.
  - It can rewrite the holder's challenge so that it no longer asks for a standby signature. A
    holder from before that check does not ask for one. The successor then sends no standby
    signature, and is rejected.
- The handover then waits until the host relays the messages unaltered. The wait also ends when the
  key that answers for the successor signs an admission of the new key. For a turn's member, it also
  ends when the candidate registers the new key.
- An admission names a key, its ML-DSA-65 key's id and a release, and stays good for them. Nothing
  revokes it but a change of the key that signed it or, for a turn's member, a registered standby
  key.
- A host may keep a copy of an admitted enclave's sealed standby key, and its admission. It can then
  take the keys into that enclave again, if the vault names the same release again. It can do so
  before the enclave that the operator meant to admit.
- That enclave runs the same code, so it signs only honest states, but its host can then stall.
  Changing the configuration makes a new release, which no earlier admission names.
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

`SeedReceiver` on Arbitrum accepts a seed only from the relay's aliased address. It accepts it only
for the epoch that the schedule fixes for its turn, and only before that turn's draw deadline. From
that deadline, its answer for the turn is final.

Relayers run in members' trading servers under `[seed_relay]`. A relayer's beacon node, Ethereum
providers and signing endpoint are reached through the host, and are untrusted. Each read that
decides what the relayer relays is a strict majority's, or is checked again on chain. A wrong answer
therefore costs a relay, never a wrong seed.

Known limits:

- The relay trusts Ethereum's consensus for its block roots. The mix itself can be biased by the
  proposers of the epoch's last slots. Each of them can withhold a block, and so choose between two
  mixes.
- The relay trusts Arbitrum's inbox for delivery.
- Arbitrum One's sequencer can hold a relay's message for 24 hours before anyone may force its
  inclusion. A relay that misses the draw deadline is rejected. The schedule therefore gives a relay
  two days.
- A turn with no relayed seed draws from a fallback. The fallback is the last relayed seed, hashed
  with the turn's number and with the hash of an Arbitrum block. That block is the one in which the
  fallback was first fixed after the deadline (`SeedReceiver.fixFallback`).
- No fallback is known while the set that draws from it can still be chosen. Whoever can withhold
  every relay until a deadline chooses between the mix and that fallback.
- Arbitrum's sequencer makes each block and orders every call. It can therefore steer a fallback
  turn's draw by grinding the recorded block's hash. It can also leave the turn undrawn, with the
  member before it named, by withholding the record for more than 256 blocks after that block.
- A relayed seed is unaffected by any grinding or withholding by Arbitrum's sequencer.
- Once the block is made, its hash is public. Members' trading servers configured with `[liveness]`
  record it within seconds, whether they are following or holding a turn. Withholding the record
  otherwise takes a time when no such trading server is running.
- No turn draws before the first seed arrives. The timelock may replace the receiver, as after an
  Ethereum fork. A turn with no seed in the new receiver then draws from the last drawn turn's seed,
  hashed in the same way.
- Nothing relays by itself, and `[seed_relay]` is optional. Once the receiver holds an earlier seed,
  a relayer raises the Critical alert `seed_missing` for any turn whose draw deadline has passed
  with no seed.
- The relay reads each fork's `BeaconState` at the indices of one of two layouts. One is Electra's,
  whose fields fill a 64-leaf tree, as Electra's and Fulu's do. The other is Gloas's progressive
  container.
- The relay counts epochs from 12-second slots. It accepts only the fork versions with which it was
  deployed, each in the layout with which it was deployed. The relayer hashes only Fulu and Gloas
  states.
- A later fork stops relays until a release of the trading server reads its state. Unless the fork's
  version was listed at deployment, a new relay and receiver must also be deployed. Turns draw from
  the fallback meanwhile.

## The log check before withdrawals

The check applies during a turn whose set names two or more members. The enclave then signs a
withdrawal only for an approval at or below the head of the log that the last check verified.

Turning rotation off leaves the drawn turns in place, as the vault's `rotationEnabled()` counts
them. The drawn turns therefore still hand the keys on at their boundaries, and the check applies
until an installation ends them.

A check is another member's verification of the log through a checkpoint:

- At a handover, the check is the successor's own replay of the log through the checkpoint that it
  was handed.
- At a promotion, the check is the promoted member's replay through the vault's checkpoint that the
  promotion fixed. The exception is when that member sequenced part of the range, as after its own
  upgrade.
- While a member holds a turn, the check is an attested verification of a checkpoint. The
  verification is bound to the turn's boundary, its assignment and the vault's signer epoch.

While a member holds a turn, the checkpoint checked is one of these:

- at a boundary that the holder holds on through, the first checkpoint after its `TurnTaken`;
- within the turn, the latest checkpoint written, once one covers the earliest approval that waits
  past the verified head.

The holder's enclave asks the members of the turn's order, first to last, in questions that it
signs. A member answers only from the checkpoints that it verified under that signing key. These are
checkpoints that the trading server writes anyway. A turn with no withdrawals therefore asks for no
check past its boundary's check.

A member may answer only if it sequenced none of the instructions since the last verified head,
under any release, and runs no release that did. These decide it:

- the log's `TurnTaken` instructions;
- the promotions and skips that the schedule records;
- the keys' own record of each release that handed them on past that head.

These are not asked: a member promoted or skipped to after the assignment in office, a member with
no handover endpoint, and the holder's own candidate.

An approval made during a turn therefore waits for the check of a checkpoint that covers it. That
checkpoint is the latest one written when its check comes due. The check usually completes while the
checkpoint is on its way to finality. With members answering, a withdrawal is therefore signed as
soon as the vault holds its checkpoint, as without the check.

Payouts stay anchored to the roots that the vault accepted. A member of the set cannot be paid on a
branch that no other member holds.

The verified head is sealed with the keys after every check while the check applies. A handover
therefore carries the latest one, and a host that restores an older copy only delays payouts. With
no verified head, the next check covers the range from the latest `TurnTaken` to the checkpoint that
it checks.

Known limits:

- A skip that a reorganisation removed is never mirrored. A promotion's standby keys, and an older
  copy of the keys that a host restores, record only the handovers that they themselves saw.
- A check binds a release, not a host. A host that also runs another member's release can feed that
  enclave the branch that it withholds, and have it verified.
- The rule limits neither delay nor censorship. A host may keep its trading server from asking, or
  members may not answer. Payouts then wait until one answers, or until the next handover, and
  `log_check_pending` is raised after 30 minutes.
- A check stays on its checkpoint until a member verifies it, or the turn changes. Approvals after
  that checkpoint therefore wait for that check, and then for their own.
- A boundary whose turn nobody drew logs no `TurnTaken`, so approvals wait for the next drawn turn.
- A start from a snapshot past the verified head cannot say who sequenced the range. It asks no one,
  and raises `log_check_unattributable` until a full replay or a handover.
- A trading server's start, and a member's replica, take a daily snapshot only under these
  conditions:
  - the log on the host holds the snapshot's checkpoint;
  - that checkpoint is at or before the vault's finalised one;
  - where the vault accepted a checkpoint at the snapshot's sequence number, the snapshot is of the
    root that the vault accepted there.
- A snapshot of a checkpoint that the vault did not accept rests on the vault's later checkpoint,
  which its replay must reach.
- The state and the replay state at the snapshot's checkpoint are the signing key's word. A signing
  key that signed a false one is caught by any replay that passes the checkpoint, in ranges or
  whole, not by the start.
- The host can withhold the newer snapshots, so that a start goes on from an older one and replays
  more of the log. It can also remove the log's segments before the newest usable snapshot's
  checkpoint.
- A start with no usable snapshot then puts the segments that it lacks back from the archive's
  bucket, before it replays the whole log. So does a start with a posted head older than the links
  that the snapshot carries. A rebuild of the account history index puts back the segments that it
  takes.
- Each of these will not serve where neither the bucket nor an archive mirror gives the segments
  back. The rebuild then fails, and raises `history_recovery_failed`. A start never takes a snapshot
  that the vault has not finalized.
- A trading server or a member that started from a daily snapshot did not replay the log before the
  snapshot's checkpoint. Its own check at a handover or a promotion therefore counts only for a
  range that starts after that checkpoint.
- A member answers another's question only for a range that starts after that checkpoint. The
  question names the range, under the asking enclave's signature.
- A member starts from a snapshot taken before the turns of the member in office began. While each
  check counts, the last check's range starts where those turns began, after the snapshot. The
  member's replay from the snapshot therefore covers that range, and its own check at the first turn
  that it takes counts as the log check.
- After a check that did not count, the range may start earlier. With two members in the set,
  payouts then wait until the set changes, as after any check that does not count.
- A trading server set up to take no turns signs no withdrawal while the check applies, and raises
  `log_check_unavailable`.
- Instructions other than withdrawals stay exposed to a branch that the host withholds. They stay
  exposed for at most one heartbeat interval past the newest sequence number that another member
  confirmed.
- With a one-member set, or with no turn that applies, as once an installation ends the turns, only
  the posted roots gate payouts.
- After rotation is turned off, no turn is drawn past those already drawn. The holder of the last
  drawn turn keeps asking for checks within it.
- A trading server may hold an approval while it does not hold that last turn, for example before
  the log mirrors a promotion into it. The approval then waits for the installation that ends the
  turns, and is then signed with no check of its range. The trading server raises
  `log_check_awaiting_installation` while one waits.

## Liveness and promotion

The schedule records each turn's assignment. The assignment names the member that holds the turn,
its position in the turn's order, and the generation in which it holds it.

Each member's enclave also keeps a standby key pair, an address and an ML-DSA-65 key. Another
enclave vouches for it with both halves of its own pair, and the member's candidate account
registers it. The vault can then make that pair its signing key in a promotion.

Block time on Arbitrum is divided into slots of one heartbeat interval. Anyone may mark a slot as
witnessed while it runs.

### Heartbeats

While a turn names the operator, the operator's enclave posts an `engine.log-head.v2` head as its
heartbeat, normally twice per heartbeat interval. The trading server posts a head only after one of
its reads of the chain. The reads come at least six times per interval, spaced so that a whole
number of them makes half an interval.

A read or a send slow enough to pass the time at which a post is due delays that post. The post then
goes at the first read after the slow one finishes.

One failed or late head leaves at most one slot without a head. A promotion needs `heartbeatMisses`
such slots in a row, at least three under any rule that the schedule accepts. A turn's first head
under its assignment must be included within the take window, of at least two slots. One failed
first head therefore still leaves the next in time.

At the first turn after none named the operator, the trading server reads the chain every second. It
starts from the moment its latest trusted time sample allows that true time has reached the turn's
boundary. It measures that moment on a monotonic clock running up to 500 parts per million slow or
fast, whatever the host clock reads.

It keeps reading every second until one of these happens:

- true time has certainly passed the boundary by 30 seconds;
- the turn's first head has been sent;
- the send of that head has failed.

The pacing of a head posted before the turn does not hold back the turn's first head. The turn's
first head goes out at the first of those reads after the chain names the turn and a member has
confirmed the log. It waits only for any send that the relayer still has pending from before the
turn to be included, as the next paragraphs limit it.

Under the tightest rule, at 49-second slots, that is within half an interval of the boundary. The
exception is when the agreed block and the confirmation together trail the boundary by about 23
seconds.

Consider a first head sent 30 seconds and one read after the boundary, whose send then failed. Under
an interval shorter than 90 seconds, with a tolerance near the interval, that head would reach the
chain in time only through the members' relays.

### Relays by members

When the chain's newest head is older than five sixths of an interval, each member relays the newest
head that the operator signed. A head that a member's stream brings after that point is relayed at
once, rather than at the member's next read. The next read could come after the head's signing time
has left the head tolerance.

The operator's own heads are due every half interval. Members therefore relay a head only when the
operator's posts fail or are slow to be included.

A send that the relayer's endpoint accepts, but that is never included, holds the operator's later
posts. It holds them for one heartbeat interval from the send, and up to one and a half intervals,
until the next post due after that replaces it at its nonce. Through that time the operator still
signs its heads, and the members' relays carry them.

### The heartbeat rule

The schedule's deployment sets these values, within limits that the contract enforces:

- the heartbeat interval;
- the number of missed slots before a promotion (`heartbeatMisses`);
- the take window (`takeWindow`).

At launch, the interval is 140 seconds, and a live head's signing time may differ from its block's
by up to 40 seconds. A promotion needs three missed slots, and the take window is two slots.

The deployment fixes the limits within which the timelock can later move these values:

- 90 to 140 seconds for the interval;
- 30 to 60 seconds for the tolerance;
- three to five slots for the misses;
- two to four slots for the take window, under a switch budget of 20 seconds.

### Confirmations

While the turn's set has another member, the enclave signs a head or a checkpoint only at a sequence
number that another member's enclave confirmed holding. The operator therefore runs, and posts
checkpoints, only while another member confirms its log. It stops accepting instructions once its
log runs more than one interval past the newest confirmation.

A checkpoint is the log entry after its sequence number. The operator therefore timestamps nothing
past a checkpoint until another member confirms that sequence number. For a member current with the
log, the pause lasts about one stream delivery, one sync and one round trip.

A checkpoint taken at the regular pace holds back timestamping for at most 250 ms. If no member
confirms its sequence number by then, it is not signed, timestamping goes on, and the next
checkpoint covers that sequence number. Members that trail the log, as they do while they move to
follow a new operator, therefore never cause a market to lose its price.

Once such checkpoints have been skipped for 30 seconds, the next one waits for a member however long
it takes, under Warning `checkpoint_deferred`. A handover's final checkpoint always waits.

### Promotion

Once `heartbeatMisses` witnessed slots pass with no head of the signer epoch, anyone may promote the
next qualified member in the turn's order. The vault then moves its signing key to that member's
vouched standby key pair, in a new signer epoch, with no timelock.

Detection takes `heartbeatMisses` to `heartbeatMisses + 1` intervals after the last head that was
included. That is 7 to 9.3 minutes at the launch values, and at most 10 minutes under the deployment
limits. Each promotion adds the promoted member's start. Each member in the order that fails to
start adds one more detection window.

A promotion names the first member in the order that has a promotable standby key and never held the
keys of the turn. That holds whether or not the member was drawn or skipped to. The promotion names
the key holder last.

Whether a drawn or skipped-to member received the keys is the key holder's choice. The holder's
rejections therefore never move one member ahead of another. The search runs from the current
position through every member of the set, so a promotion is rejected only when no member qualifies.

### The key holder

The key holder is the candidate that owns the release which signed the signer epoch's newest
verified head. A verified head is one whose ML-DSA signature `LogHeads` checked. The registry binds
each release to one candidate for good.

The deployment's release belongs to the deployment's operator. Any other release belongs to the
first candidate that the timelock approves it for, or installs on it. A release off which its
candidate has moved therefore still names that candidate, and no other candidate can take the
release.

A head counts only if its enclave signed it after a certain turn began. That turn is the latest turn
drawn while the registry named its own operator. It is the first turn, or the first after an
installation.

Without such a head, no member has taken the keys in the epoch since then, so they are where the
epoch found them. They are with one of these, in this order:

- the member of the latest turn that a member took or a promotion reached;
- in a turn that the epoch began in, the member whose registered enclave the timelock installed;
- otherwise, the source of the earliest turn since then. That is the operator in office when turns
  begin, or after an installation, whether or not the installed operator took the outgoing
  operator's keys.

An installation that keeps the signer epoch therefore assumes that the outgoing operator handed the
installed one its keys. When it has not, the timelock installs a new signing key.

A skip that passes a member holding the keys records it as having held them, and as the epoch's key
holder. No promotion then names it in that turn. The next turn's skips pass it, and the next turn's
promotions take it last.

A holder that withholds the keys therefore cannot take the turn itself, and cannot choose whom a
promotion names. It can still hand the keys to the member that a skip names next in the order, which
the seed fixed.

The chain cannot see one case. A member that the draw or a skip named may take the keys off chain
and get no head included. The chain then still names the earlier holder. A promotion can then name
that member ahead of the members that it kept out, and the earlier holder is recorded as having held
the turn's keys.

At the launch values, one skip falls due before an untaken turn's promotion. That promotion then
waits out the skip's two-slot window, at whose end the next skip falls due with it.

### Skips

A turn's member takes the turn with its first head under its assignment, which `LogHeads` latches.
Once `takeWindow` witnessed slots pass with no latch, anyone may skip the turn. The slots are
counted from the latest of the boundary's slot, the assignment's slot, and the last change of
signing key's slot.

The skip passes the turn to the next listed member in its order that has held no assignment of the
turn, other than the key holder. It does so in a new generation, with no change of signing key.

A turn whose current assignment is a promotion is never skipped, since only missed heads move the
turn on from a promoted member. No skip happens while the guardian has retired the signing key
either, because no head can latch then.

The deployment's minimum take window exceeds the handover's switch budget, plus one interval, plus a
head's inclusion, which the head tolerance limits. That holds at every interval that the limits
allow.

The deployment sets the switch budget to cover the measured switch. It adds the holder's and the
successor's reads of the turn's latest assignment after the stop. Each read takes ten round trips to
the custody providers in turn, or eleven while a provider's newest block is past the agreed block.

The take window and the current heartbeat rule always leave the first skip's member time to take the
turn before the promotion for an untaken turn could pass. That promotion waits out the take window
of any skip that names the current assignment, however late the skip is included. The member can
sign its first head before its trading server stops, which happens 15 seconds ahead of any
promotion.

### An untaken turn

Anyone may promote the next qualified member once all of these hold:

- `heartbeatMisses + 1` witnessed slots have passed after the later of the boundary's slot and the
  last change of signing key;
- the turn's assignment is unlatched, in a set of two or more members;
- no skip's take window runs.

This holds even while the incumbent posts heads. Those heads bind the incumbent's own earlier turn,
and latch nothing.

The incumbent, which holds the keys, comes last. Its own standby key, which fences its old key out,
is promoted only when no other member qualifies.

Who qualifies does not move either the skip count or the promotion count. No listing, release or
standby change therefore brings a promotion earlier. With no member qualifying, the promotion is
rejected after the incumbent has stopped, and the governance fallback below applies. An unwitnessed
slot restarts both of those counts, so a chain outage across a boundary gives the member a fresh
window.

### Handing over after a skip or promotion

Skips and promotions act once Arbitrum's sequencer confirms them. The key holder admits the
assignment that the custody quorum's latest agreed block shows. The member that the assignment names
takes the keys under it. The assignment is bound to the signer epoch and the turn. It is also bound
to the assignment's position and its generation.

The holder reads the assignment again before it stops, and before the keys go. The member reads it
again before it seals them. A reassignment in between therefore leaves the keys with the holder,
which then serves the member named.

A skip's member is admitted once the holder's log shows the skip's set naming it with notice. That
happens before the log mirrors the skip at finality. The member's own upgrade to another approved
release waits for that mirror. The log check therefore never counts the member's instructions as
another member's to check.

The member logs `TurnTaken` only once the mirror applies the skip. The operator's share for the time
before that goes to stakers.

A member that took the keys and was then skipped keeps sequencing until it hands them to the member
now named. It earns the operator's share only until the log mirrors the skip. A holder whose skip a
reorganisation removed hands the keys to the member that the schedule names again.

A skip's member with no copy of the log, or one restarting, reads the skip at its start in the same
way, before the skip is final.

A holder that the registry no longer names does not restart as a holder, just as an incumbent past
its boundary does not. Such a holder is one that a later skip or a reorganisation moved past. It
follows, its keys stay sealed, and the turn moves on by a later skip or by the missed-head
promotion.

A running member that handed its drawn turn to a skip's member takes the turn back once a
reorganisation removes the skip.

### The governance fallback

Once no position in the order qualifies, the order is exhausted, and the governance fallback
applies. The timelock turns rotation off. Once the drawn turns have ended, one timelock batch
installs an operator with `installOperator`, and then names its release with `setCurrentRelease`.

The last drawn turn's member stays named until the installation. The vault therefore names that
member's release until the batch, and the fallback's release from it. It never names the release
that it named before rotation turned on.

The fallback takes at most the 10-minute detection limit, plus the timelock's delay, plus up to two
turns for the drawn turns to end. At launch values, that is below the 14-day exit period.

### The promoted member

A promoted member starts at a block that the custody quorum agrees on, before finality. It serves,
from its first answer, the public certificate that its standby TLS key obtained while it followed.
Clients and following members therefore verify it against public roots. A member whose standby key
obtained no certificate serves a self-signed one, and orders a public certificate
(`certificate_pending`).

The outgoing operator may return as a member. It waits until a final block shows that its signer
epoch ended. It then sets aside the instructions that its key sealed past the last head that its
epoch posted, or all of them if it posted none. It then rebuilds its copy from the current operator,
and raises `superseded_tail_set_aside`.

### The old operator's stop

The old operator stops by its own clock before the earliest promotion on either path could pass.
This assumes that Arbitrum's block timestamps lead true time by no more than 10 seconds, and that
its monotonic clock runs no more than 500 ppm slow.

The old operator also stops whenever its reads cannot rule out a promotion within the 15-second
margin. That happens, for example, during an Arbitrum sequencer outage, or a lost custody quorum
lasting about `heartbeatMisses` intervals. It resumes at its first read that rules a promotion out
again.

For a set with no other member, a read showing that no promotion can pass keeps the operator
running, without a newer read. It runs until 15 seconds before the later of the next turn boundary
and `promotionDueAt`.

With no turn naming the operator, or no schedule, such a read keeps it running until 15 seconds
after the first boundary at which a drawn turn could start. That boundary is a day after the
earliest rotation set takes effect. If no set applies or waits, it is at least eight days
ahead.

Until that boundary, from which another set may apply, such a read lets checkpoints pass
unconfirmed. Heads then go out at the tip of its own set's turn only.

Retiring the signing key does not by itself stop the operator from sequencing. The retired key's
heads are no longer included, and `promotionDueAt` goes on counting the retired epoch's deadline.
The operator therefore fences itself once that deadline nears. A signing key that the timelock then
installs starts a new epoch, with a fresh count.

Known limits:

- An Arbitrum reorganisation of the block at which a promoted member started can remove its
  promotion after the member has traded. The member then stops, and raises `promotion_reorged`.
- The member resumes only if a final block records the same promotion with the same commitments.
  Otherwise, it sets aside what it sequenced, and the key.
- Two copies of one key, which only a host keeping or restoring a sealed copy can run, can serve
  together until the losing copy reads the conflicting posted head.
- If the host blocks the losing copy's reads, the two copies can serve together until the stop time
  that copy last computed. One interval therefore does not limit the overlap.
- A host may roll its member back within the unposted window, keeping the answering members from
  seeing what the member signed. It can then make the member sign a second history over at most that
  window. That is the member's fault, and [fault proofs](#fault-proofs) make it provable.
- A heartbeat proves that the enclave sequences, not that clients are served. A host can keep its
  own turn halted with held heads, through a benchmark-sync hold or a trusted-time halt, until the
  turn ends.
- A start holds for the benchmark worker's snapshot only when it finds a rollover unpaid. It also
  holds when its next rollover falls before the worker's next snapshot.
- A held head names the newest sequence number that another member confirmed, not the log's tip. A
  trusted-time halt stops the signed stream. A tip that no member had received by then could
  therefore never be confirmed, and requiring it would promote a member through every such halt.
- A held head can therefore trail the log's tip by the instructions that no member received before
  the hold, at most one interval's worth. Those instructions stay exposed as any unconfirmed
  instruction is, and a hold timestamps nothing past them.
- A standby key's registration is sent by the candidate's own account. A candidate that does not
  send it is therefore not promotable.
- The registration also stores the blob of the key's ML-DSA-65 key, about 19.3M gas that the
  candidate pays once per key. The operator nonetheless counts that member's confirmations on the
  key once its enclave has verified the key's attestation.
- The chain learns of a handover only from the taker's first head. A member that the draw or a skip
  named for a turn may take the keys and get no head included. Such a member has taken the keys
  silently, and leaves the earlier holder named as the key holder.
- A promotion after a silent take can name that member ahead of the members that the silent take
  kept out. It records the earlier holder as having held the turn's keys.
- One included head of a member that took the keys silently makes it the key holder, and a promotion
  then passes it. The member took a turn to which it was entitled, and the chain cannot observe an
  off-chain handover. Taking a turn with no head included is therefore not counted against it.
- A newest verified head whose release belongs to no candidate leaves the key holder unknown. Skips
  and promotions are then rejected with `KeyHolderUnknown`, for which a member's liveness caller
  raises `liveness_key_holder_unknown`. That lasts until a member takes the keys, or until the
  timelock approves that release for the candidate whose enclave runs it.
- Only the timelock can make the newest verified head's release belong to no candidate. While
  rotation is off, it would have to name on the vault a release that it never approved or installed
  for a candidate. The enclave that runs that release would then keep the keys into the turns.

## Fault proofs

Anyone can submit to `FaultProof` two signed artefacts of one signer epoch, at one sequence number,
that cannot both be true. A signer epoch is the span in which the vault accepts one signing key. An
artefact is one of five kinds:

- a signed `engine.checkpoint.v3` checkpoint, whether or not it was posted to the vault;
- an `engine.log-head.v1` or `v2` head;
- an `engine.command-origin.seal.v2` command seal;
- an `engine.response.v2` answer, as the API signs it for a client that asks for version 2;
- an `engine.frame.v2` stream frame, as the API signs it on a connection opened with `version=2`.

Two artefacts conflict when they differ in one of these values:

- the state root;
- the command prefix, the running digest of every command up to the sequence number. A
  checkpoint signs it as its prefix, a head as its link, and a version 2 answer or frame as its
  prefix;
- the seal link, the chained digest that a command seal signs, as [Seals](#seals) describes.

A seal is never compared with a prefix. When `FaultProof` accepts two conflicting artefacts, it
strikes their signer epoch. A strike invalidates the epoch's checkpoints that are not settled, as
described below.

Checkpoints, heads and answers carry two signatures, ECDSA and ML-DSA-65. `FaultProof` checks both
against the epoch's signing key. A frame at a chain point carries both. So does the frame just
before a bare chain point, with that point's ML-DSA-65 signature, which signs that frame's digest.
A seal, and a frame that no chain point signs, carries an ECDSA signature alone, which is checked
against the epoch's signing key.

A posted checkpoint is submitted in its signed form, taken from the transaction that posted it. The
signed checkpoint therefore stays valid evidence after a strike invalidates it, and after another
checkpoint is posted at its sequence number.

**How fast a strike lands.** A strike is one transaction from anyone, and it needs no commitment
first. It invalidates only checkpoints that are not settled. A checkpoint is settled once its
challenge window has passed and no hold is on it or an earlier checkpoint.

A withdrawal, a distribution claim and a MONKEY mint prove only against a settled checkpoint. A
strike therefore acts before any payment against the checkpoints that it invalidates. The challenge
window and the cap on payments against young checkpoints give watchers the time to submit a proof.

**What a strike does.** The vault invalidates the epoch's checkpoints that are not settled,
together with every checkpoint after them. It moves its latest checkpoint back to the last one left.
Every read of an invalidated checkpoint answers as if the checkpoint had never been posted, and the
exit never takes one.

A strike never moves the vault back past a checkpoint that a payment proved against, because
payments prove only against settled checkpoints. The vault's used nonces and claimed
totals stop anything from paying twice.

The vault also retires the current signing key in three cases:

- The struck epoch's key is the current signing key.
- The struck epoch is an earlier epoch, and the current signing key has the same address as that
  epoch's key. That happens when the timelock installs an earlier key's address again.
- The strike invalidated at least one checkpoint.

In the third case, the current signing key's history includes the invalidated checkpoints. Either
the current epoch began from the last of them, or the current key signed checkpoints after them. If
the current key signed those sequence numbers again, the key would itself sign two conflicting
records at one sequence number.

Once the vault retires the key, withdrawals, distribution claims and claim roots pause, and so do
MONKEY mints. The pause lifts when a checkpoint of a later signer epoch is settled. Nothing else
lifts it.

A strike may be of an earlier epoch whose key differs from the current signing key. If all of that
epoch's checkpoints are settled, the strike invalidates no checkpoint. Such a strike neither retires
the current key nor pauses payments.

A strike that retires the key marks the current epoch as struck. While rotation is on,
`OperatorSchedule.promote()` is then due at once. The promotion never names the member that
`LogHeads.keyHolder` finds holding the key. Nor does it name any member that held an assignment of
the current turn, since such a member may have taken the struck key by handover.

`FaultProof` calls `promote()` in the same transaction. If that call cannot run, anyone can call
`promote()` again. The vault accepts the promotion although its signing key is retired.

A promotion records two anchors for the promoted member's copy of the log. These are the outgoing
epoch's latest verified log head and the vault's latest checkpoint. After a strike, the promotion
records the latest checkpoint that the strike left, and no head of the struck epoch.

After the guardian has retired the signing key, a strike retires nothing further and the vault
accepts no promotion. The guardian's halt therefore holds until the timelock acts. Such a strike
still marks the epoch as struck in the checkpoint store. The trading server that signs under that
epoch's key therefore stops accepting client requests.

`LogHeads.keyHolder` names the member that holds an epoch's signing key. For a struck epoch,
`keyHolder` counts none of the epoch's heads, so it names the member that held the key when the
epoch began.

The schedule's standby check stores the vouches that each standby key rests on, at most four. A
vouch by the vault's signing key stores the vault's current epoch. A vouch by another standby key
stores the epochs that the vouching key holds and that no strike has marked. It does not pass on the
vouching key's root vouch.

The vault's timelock may give a standby key a root vouch, before or after its registration. No
strike marks a root vouch. The timelock can already install a signing key with `setSigner`, so a
root vouch gives it no new power.

A standby key is promotable while it holds a root vouch, or a vouch of an epoch that no strike has
marked. A key that was once the vault's signing key is never promotable. The current epoch counts as
struck once a strike retires its key.

Each member's trading server has its standby key vouched for again under each new signer epoch. It
asks the new epoch's signing key for a vouch, and sends the vouch to the schedule's standby check
from its liveness caller's account. Anyone may send such a vouch, since it only adds an epoch that a
current voucher signed for that key. The key keeps its earlier vouches.

After a strike, a key stays promotable only with a root vouch, or with a vouch of an epoch that no
strike has marked. A vouch under the current epoch never helps against a strike of that epoch. A
strike of an earlier epoch can mark the current epoch too, when it refuses a checkpoint that the
current epoch's history runs through. A key vouched for under those two epochs alone then needs a
third epoch or a root vouch.

The launch's first epoch has no earlier epoch. The deployment's timelock batch therefore gives every
member's standby key a root vouch, and so does the batch that approves a later member. A strike of
the first epoch then leaves those members promotable, and the vault promotes one of them at once.

Every member's trading server watches the current set, and raises the alert
`standby_keys_single_epoch` while no promotable key in that set rests on more than the current
epoch. A root vouch counts, and so does another epoch that no strike has marked.

The count takes only the keys that a promotion past a strike of the current epoch could install. It
leaves out each member that held an assignment of the current turn, or that held the turn's keys.
It also leaves out the member that the promotion treats as holding the struck epoch's key. And it
leaves out each member that the registry does not list under the admin key that its set adopted.

When every member's standby key rests only on a struck epoch, no member is promotable. In that case,
withdrawals stay paused until the timelock's `setSigner` installs the next enclave, after the
timelock's delay.

When a strike makes a member's standby key unpromotable, the member's trading server raises the
alert `standby_key_excluded`. The schedule never registers the same key twice, and takes no further
vouch for an unpromotable key. The member's operator therefore restarts the member's trading
server, and the restart seals a new standby key to register.

The trading server whose signing key was retired rejects every client request, as a trading server
frozen for a move to a new vault does. It posts no checkpoint, and the vault would reject any
checkpoint that it signed. It raises the alert `checkpoint_struck`, keeps answering reads and the
stream, and does not resume trading in that process.

The trading server learns of the strike from the event that the strike's transaction emits. It also
reads, every few seconds, the vault's record of the signing key that a strike last retired. A strike
whose event the trading server never read therefore still freezes it.

With rotation on, the promoted member starts from its copy of the log. A promotion that follows a
strike records no head of the struck epoch. The promoted member cuts its copy back to the recorded
checkpoint when the promotion records no head at all, and a strike retired one of these signing
keys:

- the key of the epoch that signed the recorded checkpoint;
- the key of a later epoch.

The cut also drops the commands of a member that an earlier strike promoted, if that member failed
before it posted a head. The dropped commands never return to the log. The promoted member's first
command then records the rollback, and every market reopens through its pre-open window.

With rotation off, the next enclave's `--new-key` start cuts its copy to the vault's finalized
latest checkpoint in the same way. The trading server reissues unpaid approvals under the new epoch,
and a nonce paid before the strike stays paid.

**What pays.** A proof pays only if both of its artefacts carry both signatures. The proof then
slashes the whole self-bond of the member that the artefacts' turn assignments name. Half of the
bond is held for the member's appeal, and the rest is the reward. A checkpoint or a v2
head signs its turn and its position in that turn, and the schedule's assignment at that place names
one member.

An assignment counts only if it held office under the epoch. An assignment held office under an
epoch when `LogHeads` accepted a head of that epoch which binds the assignment. That head must have
reached `LogHeads` while the assignment was the turn's current one.

An assignment that did not hold office under the epoch names no member. When one artefact names no
member, the proof names the member that the other artefact names. Whoever signs a forged artefact
therefore cannot void the slash by making it name such an assignment. The two artefacts must not
name two different members.

The prover first calls `FaultProof.commit` with a commitment to both artefacts and a recipient. The
prover then calls `strike` from a later block. The first such proof of an epoch slashes the member's
self-bond into `FaultProof`. `FaultProof` holds half of it for the member's appeal and keeps the
rest as the epoch's reward.

A later proof that names the same member takes the reward over when its recipient's commitment is
earlier than the commitment of the reward's current recipient. The reward stays open to such proofs
for one challenge window after the first. Anyone can then call `FaultProof.settle`, which pays the
reward to the recipient with the earliest commitment.

A copier can commit only after it has seen a proof, so its commitment comes after the prover's. The
copier therefore cannot take the reward, even if its strike lands first or the prover's first
attempt fails.

These proofs strike the epoch but earn no reward:

- a proof that includes a seal, or a frame that no chain point signs;
- a proof whose artefacts name two different members;
- a proof whose artefacts name no member;
- a proof that names a member with no self-bond.

Two v1 heads name no member, because a v1 head signs no turn assignment.

**The operator's haircut.** Two `engine.log-head.v2` heads of one assignment that name different
links at one sequence number can also be submitted to `FaultProof.prove`, which is separate from a
strike. `FaultProof.prove` emits the event `FaultProven` once per assignment. The engine then cuts
the assigned member's operator share by a haircut that starts at the recorded penalty and falls
linearly to nothing over its decay period. The withheld part goes to stakers.

The trading server mirrors proven faults only from a contract whose `vault()` is the custody vault.
Once the schedule's governance record names a fault proof contract, the trading server mirrors them
only from that contract.

The schedule creates its record as it deploys. The registry's timelock fills it once, with a vote
contract over the schedule and a fault proof contract over its vault. The trading server reads the
record at the newest finalized block, while the registry names the configured schedule there.

A configuration may name a fault proof contract other than the one that the record names. The
custody watcher then stalls before it mirrors anything, and the trading server does not record that
contract in its log. The trading server reads the record the same way before it starts, and does not
start under such a configuration. After a voted activation, it records the fault proof contract only
while the record that it last read names no other contract.

**What it does not catch.** A strike needs two conflicting signatures. These cases give none:

- A false root over the true history, signed once. No second artefact conflicts with it, so it is a
  matter for a replay dispute.
- A false answer that names the true history.
- Censorship, delay, and an answered instruction left out of the published log.
- A version 1 answer or frame, which names no history. A client must ask for version 2 to hold
  evidence.
- A version 2 answer or frame at a sequence number where no other signed artefact of its epoch
  stands.
- Artefacts under different signer epochs, such as the history that a promotion discards, and
  artefacts at no shared sequence number.

Known limits:

- A forger that holds the ECDSA key alone can sign a seal, or a frame that no chain point signs.
  Either strikes and pauses, as any artefact does, but pays nothing. A genuine answer stripped of
  its ML-DSA half does the same.
- Whoever holds a signing key can therefore stop payments until the next signing key takes over.
- Whoever holds an epoch's key chooses which member a proof names, among the members that held
  office under the epoch. The key holder can therefore direct a slash at any of those members. By
  committing to its own proof first, the key holder is also paid the half of that member's bond that
  is not held.
- Directing a slash needs a key outside an honest enclave, and that key can already sign checkpoints
  and withdrawals.
- A second member may also have held office under the same epoch. The holder of the epoch's key can
  then void the slash, by making the two artefacts name the two different members.
- A member that holds its own epoch's key can commit to a proof against itself before it forges
  anything. Its commitment is then the earliest, so the reward pays it the half of its self-bond
  that is not held. The watcher who found the fault is paid nothing.
- Half of every slashed self-bond is held for the member's appeal, whoever proves the fault. The
  rest goes to the earliest committed prover, whoever that prover is. A self-reported fault
  therefore costs the member half its bond, unless stakers uphold its appeal.
- Buying that vote can cost the member less than the half, as
  [Appeals of a held self-bond](#appeals-of-a-held-self-bond) describes.
- A member paid its own half back also stops qualifying as a candidate until it bonds again,
  because the registry qualifies a candidate by its locked self-bond.
- An assignment names a member under an epoch only through a head of that epoch which binds the
  assignment and reached `LogHeads` while the assignment was current. Without such a head, no proof
  under the epoch names the member, even if the member signed two histories under it.
- While none of a member's heads land, the schedule skips the member's turn or promotes past it
  within a few heartbeat intervals.
- A forged checkpoint posted on chain under a trading server's signing key stops that server on
  `checkpoint_conflict` before any strike. The trading server holds a root that differs from the
  vault's at that sequence number. Anyone can then submit the strike.
- A strike leaves no member promotable when every member's standby key rests only on the struck
  epoch, with no root vouch. Recovery then waits for the timelock's delay, with withdrawals paused
  meanwhile. The root vouches that the timelock's batches give cover the first epoch.
- A key rests on the current epoch alone while it has no root vouch and no earlier epoch vouched
  for it. Each new standby key does so until its root vouch lands:
  - a new member's key;
  - every member's key after a move to a new release;
  - a key sealed after a promotion or an exclusion.
- A strike of the current epoch while every key rests on it alone promotes no member. The alert
  `standby_keys_single_epoch` names that state.
- A strike leaves the vault no checkpoint when no checkpoint that it held was settled, as in the
  first hour after launch. The next signing key's trading server then rejects the struck log.
- Recovery from such a strike needs a release with new genesis times and a new log, under the
  timelock's delay. The trades made before the strike are lost, and no payment was made against
  them.
- A new log after such a strike keeps MONKEY emissions only if its genesis is carried, as the launch
  log's is. Without a carried genesis, the new log cannot record the minter's fixed emission
  schedule again. Emissions then stop until a new minter is deployed.
- An epoch's key may pass by handover, in an earlier turn of the epoch, from the member that held it
  when the epoch began to another member. After a strike of the epoch, that other member can still
  be promoted if an earlier epoch vouched for its standby key, or the timelock gave it a root vouch.
- Suppose one standby key, the vouching key, vouches for another, the vouched key. The vouched key
  keeps the epochs that the vouching key keeps, which are earlier than the epoch that begins when
  the vouching key is promoted. A strike of that later epoch therefore leaves the vouched key
  promotable.
- A standby key keeps at most four vouches. A later epoch's vouch takes the place of a struck
  epoch's first, then of the lowest epoch's. A root vouch's place is never taken.
- A schedule may have no governance record, because its deployment created none, or a record that
  the timelock has not filled. For such a schedule, the trading server checks the configured fault
  proof contract only against the contract's own `vault()` answer. It mirrors the contract's faults
  when that answer is the custody vault.
- For a schedule with no filled governance record, only a configuration that the timelock approved,
  or a rotation member's own configuration, can name the fault proof contract.
- The engine marks a fault proven before the log recorded the fault proof contract as processed, and
  rejects it. The fault cuts nothing from the operator's share.
- The guardian stays a backstop for a failure that no artefact proves, such as a soundness failure
  in the zero-knowledge verifier, since a strike needs two conflicting signatures.

## Input counters

The engine counts the events it mirrors from the chain, and each checkpoint commits what the engine counted. Each
contract whose events the engine mirrors keeps its own count of those events. It also keeps a running hash over them
and the time at which each was emitted. There are six such sources:

- the vault's deposits, which the `DepositInputs` contract deployed by the vault records: `Deposited`,
  `HouseDeposited` and `SurplusBooked`, one for each deposit id;
- the staking contract: `Staked`, `UnstakeCompleted` and `Slashed`;
- the operator registry: `RotationChanged`, `Elected` and `OperatorInstalled`;
- the schedule: `RotationSetAdopted` and `TurnAssigned`;
- the parameter vote: `ProposalPassed`;
- the fault proof contract: `FaultProven`.

Each event's record holds the event's signature hash, its block number, its block time and every field of the event.
The running hash after an event is the keccak-256 hash of two values: the running hash before the event, and the
keccak-256 hash of the event's record.

**How the engine counts.** Each mirrored instruction carries its event's position in the source's count and the time
of the event's block. The engine rebuilds the event's record from the instruction's own fields and extends its count
for that source.

The engine rejects an instruction whose position leaves a gap, repeats an event or comes out of order. Nothing
changes when it does. The engine can also reject an instruction for other reasons, such as an election while
rotation is off. Such an instruction still uses up its event, so the engine's count stays equal to the contract's
count.

The engine counts the vault's deposits as the finalised frontier passes them. A deposit above the frontier can still
move in a reorganisation, so the engine counts only the deposits below the frontier. A receipt above the frontier
that differs from the vault's records is therefore not a fault, and the exit refunds it as before.

The engine also rejects a scan frontier whose block time is later than the instruction's timestamp. The checkpoint
store limits how far a checkpoint's timestamp may lie from the time of its block. That limit therefore also bounds
every frontier the checkpoint covers.

**What a checkpoint commits.** A checkpoint's inputs digest is the keccak-256 hash of the text `engine.inputs.v1`,
followed by each source's count and hash in the order listed above. A source that the engine does not count has a
count and a hash of zero. `engine replay` checks each checkpoint's digest against its own replay.

The log watcher checks the digest that the vault stored against the digest of its own copy of the log. With
`InputProof` named in its config, it also judges the counts behind that digest against the contracts, as the
[log watcher](#the-log-watcher) describes.

**Proofs.** Anyone can submit a proof to `InputProof`, which is one of the vault's dispute contracts. A proof names
a checkpoint that the vault holds and gives the counts and hashes that the checkpoint's digest commits. It then shows
one of the following:

- A source's count or hash differs from the source's own records. Either the checkpoint counts more events than the
  source has emitted, or its hash differs from the source's hash after that many events.
- A source's count is lower than the same source's count in an earlier checkpoint. The earlier checkpoint must have
  been signed under the same epoch of the signing key and the same turn assignment. The member who signed both is
  then the one punished.
- The checkpoint is stale. The source emitted an event more than the allowed lag before the checkpoint's timestamp,
  and the checkpoint does not count that event.

The allowed lag is fixed when `InputProof` is deployed. An old count with its true hash passes the first two proofs.
The third proof limits how far behind a checkpoint may report.

A valid proof strikes the epoch of the checkpoint's signing key, as an equivocation proof does. See
[fault proofs](#fault-proofs) for what a strike does. The proof also slashes the self-bond of the member that the
checkpoint's turn names, if that member held office under the epoch. `InputProof` holds half of the bond for the
member's appeal and pays the rest as a reward. The reward goes to the earliest prover that committed to a proof in an
earlier block.

A strike rejects every checkpoint of the epoch that is still inside its challenge window. A prover's proof must
still be able to read the checkpoints it names after another proof has struck them. Anyone can therefore ask
`InputProof` to keep a copy of a checkpoint that the vault holds. A proof that has struck a checkpoint keeps it too.
A prover keeps its checkpoints before it commits to a proof. A watcher keeps each checkpoint as the vault accepts it,
before any fault is known, so that a member cannot strike first to make the evidence unreadable.

A stored digest of zero commits six counts and hashes of zero. The launch vault's log counts from its first
checkpoint, so an honest checkpoint never has a digest of zero.

**What the start of counting trusts.** A log that already holds mirrored events records each source's starting count
and hash once, in an `InitInputCounters` instruction. The trading server reads them through the custody RPC quorum at
a finalised block:

- for the staking contract, the registry, the schedule, the vote and the fault proof contract, at the completed
  staking frontier;
- for a log carried from an earlier vault, at the source log's frontier, with the stakes mirrored again counted from
  zero;
- for the vault, at the finalised custody frontier, where the vault's count is the frontier's deposit count.

A new log records counts of zero before it mirrors anything. Its staking scan reads nothing until those counts are
recorded, so the trading server checks every scan window against the contracts' counts from the start. A contract can have emitted events before the block where the log's scan
starts. The new log then records its starting counts at its first completed staking frontier instead, as a log that
starts counting part of the way through does.

The engine rejects a starting point that does not match what the log has mirrored. It rejects a block past the
staking frontier and a block before the last event that the log mirrored. It also rejects a vault count other than
the frontier's deposit count.

The engine cannot check the counts and hashes themselves, so it takes them as the quorum read them. Every later count
extends them. A false starting count or hash therefore makes every later checkpoint provable by the first proof.

**Checkpoints that the trading server holds back.** The trading server signs no checkpoint in two cases:

- while the carried stakes are mirrored again, since the stakes are then behind the staking contract's count;
- before the starting counts are recorded.

Its configuration can also name the `InputProof` contract, as the launch release does. When it does, the trading
server holds back a checkpoint in two more cases:

- while a counted source may hold an event that the log has not used up and that is older than the allowed lag, less
  ten minutes;
- while `InputProof` can read a source that the engine does not count, such as a vote contract the configuration
  leaves out.

To find those sources, the trading server reads which contract `InputProof` checks for each source, as `InputProof`
itself resolves them. It reads them at the withdrawal-finality block, at its first scan and then every ten minutes.
It holds back checkpoints until the first read. It holds them back again once the last good read is 30 minutes
old.

A read that fails raises the Warning `input_sources_unread`. A source left out of the configuration raises the
Critical alert `input_source_unconfigured`. A source that the recorded starting counts leave out raises the Critical
alert `input_source_uncounted`, which only a new log ends.

For the vault, the first of these covers every deposit not yet counted, whether the trading server holds its receipt
or has not yet read it. A reorganisation that cuts the deposit scan back clears the time the scan has read through,
until the scan has read and applied its window again. After a restart, the trading server also holds back checkpoints
until its first scan of the vault's deposits.

A checkpoint held back for 30 minutes raises the Warning `checkpoint_withheld`. A trading server whose vault counts
its deposits but whose configuration names no `InputProof` raises the Warning `input_proof_unconfigured` when it
starts.

The engine can reject a mirrored instruction for its position in the count. The trading server then pages the
Critical alert `mirrored_input_refused`, since it fed the engine a gap.

**What the counts do not cover.** Only a replay dispute settles the following (see
[replay disputes](#replay-disputes)):

- the order in which the engine applies events from different sources;
- the storage that the trading server reads rather than events, such as the registry's rotation state and the turn
  it names;
- any state that the engine builds from the events it counted.

Known limits:

- A source is judged against its contract's whole history, from the time `InputProof` first resolves it. The
  governance record therefore refuses a vote or fault proof contract that has already recorded events, so neither
  source ever becomes readable with events behind it. The vault names its registry once. The deployment names it
  before the vault's first checkpoint, since a registry named later would bring its staking contract's and its own
  past events with it.
- A source's count is judged against the contract that its position resolves to when the proof is submitted. The
  registry can name another schedule for the same vault once the vault's signing key is retired. Checkpoints past
  their challenge window would then be judged against the new schedule. A move to a new vault therefore deploys a new
  vault rather than naming a new schedule for the old one.
- A source that resolves to no contract, or to a contract that does not count, proves nothing. The vote and the fault
  proof contract resolve to none until the schedule's governance record names them.
- A log records its starting counts once. A source that the configuration left out at that point cannot be counted
  later. Checkpoints then stay held back, with the Critical alert `input_source_uncounted`, until the operator moves
  to a new log.
- A log that starts counting part of the way through does not check the scan windows before the start for
  completeness. The starting count includes any event those windows missed. A new log whose contracts emitted
  events before its scan starts has the same limit.
- A proof can be submitted after the checkpoint's challenge window has passed. It then strikes the epoch, as a late
  equivocation proof does, but rejects no checkpoint.
- The reward shares the limits that [fault proofs](#fault-proofs) list. A member that holds its own epoch's signing
  key can commit to a proof against itself before it signs a false checkpoint. The reward then pays it back the half
  of its self-bond that is not held.
- A hold that lasts past a turn's take window keeps the turn's member from taking over. The turn then passes to the
  next member and, failing that, to a promotion. A promotion drops the commands logged since the last checkpoint the
  vault accepted. A hold lasts that long only while the trading server cannot sign a checkpoint that no proof could
  strike.

## Challenge bonds

The bond escrow holds the USDC bonds that challenges of a vault's checkpoints post. It takes a bond
only from a dispute contract that the vault for which it was deployed names in `isDisputeContract`.
Any failure of that call is a rejection, including a vault not yet deployed.

The dispute contract takes the bond from its challenger, which approves only that contract. The
escrow takes the bond from the dispute contract in full, rejecting a token that moves any other
amount. It records the challenger as the bond's payer.

Only the dispute contract that posted a bond settles it, and only once:

- a won challenge's bond is returned to its payer;
- a lost challenge's bond is forfeited whole;
- an inconclusive challenge's bond forfeits its share, rounded up, and the rest is returned.

The same dispute contract then pays the forfeit to the dispute's winners, never more than that bond
forfeited. One dispute's bond therefore never pays another dispute's winners. Each return and
payment is credited to its recipient. Anyone may pay a credit out, always to its recipient.

The escrow has no owner and no reserve, and holds only bonds. A dispute's winners are paid from its
losing bond, and from the stake that it slashes through the staking contract. The staking contract
sends the MONKEY to the dispute's recipient directly.

### The current bond

Each kind of dispute has a base bond fixed at deployment. The kinds are availability, price and
replay. The current bond is the base bond times a multiplier for that kind, shared by every
challenger. A challenge posts the current bond when it opens, and keeps that amount.

Every challenge, open defence and publication request that posts a bond or a deposit also
specifies the most that its caller pays. The dispute contract rejects the call when the current
bond is higher. A bond that rises after the caller read it therefore never takes more than the
caller agreed to pay.

When a challenge is lost or inconclusive, the multiplier becomes twice the one at which it was
posted. The exception is when the current multiplier is already higher. Either way, its 30-day
halving period restarts. The multiplier halves after each 30 days with no lost or inconclusive
challenge.

Each doubling therefore takes a bond forfeited at the level below it. Challenges opened together
raise the multiplier once, not once each. A challenger that keeps losing pays twice as much each
time, whatever addresses it uses.

The bond reaches at most eight times its base. The cap and the halving period are fixed at
deployment.

Known limits:

- A challenger's approval of a dispute contract lets that contract take up to the approved amount.
  A call to the availability, price or replay dispute contract takes no more than the maximum that
  the call specifies. A challenger should approve only the bond that it posts to any dispute
  contract without such a maximum.
- A bond whose dispute contract never settles it, and a forfeit that it never pays out, stay in the
  escrow. Nothing else can move them.
- Whoever loses challenges raises the bond that every challenger of that kind pays, for 30 days a
  doubling. Raising it k times costs at least the forfeits of k challenges, one at each bond from
  the base to 2^(k-1) times it.
- Any lost or inconclusive challenge holds the multiplier for another 30 days. Holding it therefore
  costs one such loss every 30 days. A challenge settles within about a day of opening, so that is a
  bond posted at about the current level.
- The escrow trusts each dispute contract that its vault names to settle and pay by its own rules.
  That includes a contract that the timelock adds after deployment.
- The multiplier stops doubling at the cap with which the escrow was deployed, eight times the base
  bond. Past that, a challenger's losses hold the bond there, but no longer raise it.

## The log watcher

`engine watch` runs outside any enclave and holds no key of the operator's. It sends transactions
only from accounts of its own. Each of these config sections specifies the key file of one account:

- `[prove]`, for an account that proves conflicts;
- `[availability.challenger]`, for an account that challenges ranges of the log. It approves a
  challenge's bond, challenges a range, and strikes or closes its own challenge once that challenge
  can no longer be answered;
- `[availability.responder]`, for an account that publishes challenged ranges from the watcher's
  copy;
- `[dispute]`, for an account that challenges checkpoints in the replay dispute game and plays the
  games of those challenges. With the section's `defend` setting true, the watcher also defends
  challenges of checkpoints that its copy reaches, as
  [The replay dispute game](#the-replay-dispute-game) describes.

The watcher does not start when two of these sections specify the same account.

The watcher follows the current operator's signed stream and public archive into a copy of the
log, as a standby does. Where neither serves a range published on chain, the copy takes the range,
as [Holds and availability challenges](#holds-and-availability-challenges) describes.

A frame verifies under the enclave that the vault names, with its ML-DSA chain points under the key
whose id the watcher's config names. Each command must carry the enclave's seal, and extend the
copy's seal chain, before the copy takes it. The watcher replays each entry before the copy takes
it.

The watcher reads the checkpoint store's `CheckpointPosted` events, and the `LogHeads` contract's
head, through three or more RPC providers as a strict-majority quorum. It compares each posted root
with the root that its replay reaches at that sequence number. It compares each posted head with the
copy's cumulative command prefix there.

It also compares every field that the checkpoint store holds for a posted checkpoint with the copy's
checkpoint entry at that sequence number. It raises Critical `watch_checkpoint_mismatch`, naming the
sequence number and the field, in two cases:

- where a field differs;
- where the copy has read past that sequence number, and the log holds no v3 checkpoint for one
  posted in the vault's current signer epoch.

A promotion can leave the outgoing key's last checkpoint with no entry. A missing entry for a
checkpoint of an ended epoch therefore only logs a warning.

A gap that the copy took from chain can lack a checkpoint entry too. The watcher still compares the
root, the cumulative command prefix, the inputs digest and the timestamp there. With `InputProof`
named in its config, it also judges the input counters. A root that differs raises Critical `watch_root_mismatch`. A prefix, inputs digest
or timestamp that differs raises Critical `watch_checkpoint_mismatch`.

No entry stands for the seal link, points root, epoch and assignment. For those, the watcher raises
Warning `watch_checkpoint_unauthenticated`, naming the gap. It reads the vault's record of each warned
checkpoint again in turn, within each poll's reads. A strike resolves the Warning once a read shows the
checkpoint gone.

The watcher raises Critical `watch_root_mismatch` and `watch_head_mismatch` where the roots or heads
differ. It raises Warning `watch_log_missing` where a posting names commands that the copy cannot
get, or receives too slowly to hold in time for a challenge.

A posted head that it does not hold, and whose ML-DSA half does not verify under the ML-DSA-65 key
of the vault's signing key, raises Critical `watch_head_forged` instead. Such a head was signed by
the enclave's ECDSA key alone. The watcher keeps every signed head that the stream carried.

A watcher that is running therefore notices a checkpoint that the vault accepted and that the
published log does not produce, whoever signed it. Nobody has to replay the log by hand. It raises
an alert on a log that does not replay to its own checkpoints (`watch_replay_refused`). It raises an
alert on an operator whose log stops extending its copy (`operator_log_rollback`).

**What it proves.** A watcher whose config has a `[prove]` section submits a proof to `FaultProof`
for each signer epoch in which it holds two conflicting signed artefacts. It also collects any
reward that its proofs claim. It refuses to start with a key that the vault has recorded as a
signing key, or that the registry names as the operator's admin key.

The watcher compares the signed artefacts that it holds at each sequence number that an alert
names. It also compares them at the sequence number of each head, answer or frame that it holds.
Those artefacts are:

- the checkpoints that the vault accepted, and the newest head that `LogHeads` holds at each poll;
- the heads that the stream carried, and its version 2 frames that a chain point signs, which it
  holds in memory;
- the version 2 answers and frames that clients hand it in a file;
- its copy's checkpoint entries and seals.

The watcher keeps a client's answer or frame only when the signatures it carries verify as
`FaultProof` verifies them. They must verify under the vault's signing key for the epoch that the
answer or frame names, as a finalized block records it.

The watcher checks up to 16 of the client's lines at each poll. It holds in memory a line that names
the history its copy of the log holds, or a line at a sequence number that the copy has not reached.
It does not hold a line that conflicts with any artefact it holds at that sequence number. It writes
a held line once it finds another history there, in an artefact or in its copy as the copy reaches
it.

It also writes a held line that its copy has not agreed with in these cases:

- the copy passes that sequence number without keeping its link;
- no copy is open;
- memory lets the line go;
- the client's file is cut short.

It writes every other line at once. That includes a line at a sequence number that its copy has
passed without keeping its link. It also includes a line read while no copy is open.

Its place in the client's file stays before the oldest line that it holds in memory alone, so a
restart reads that line again. A line that its copy agreed with is held again.

The watcher reads each posted checkpoint and head from the transaction that posted it. It uses a
posted checkpoint or head only when both of that artefact's signatures, ECDSA and ML-DSA-65, verify
as `FaultProof` verifies them.

Two artefacts conflict as [Fault proofs](#fault-proofs) defines. For each signer epoch, the watcher
submits one conflicting pair at a time, and prefers a pair that can pay. A pair can pay only when
both artefacts carry both signatures. One of them must also name a turn. An epoch that is already
struck is proven again only to claim a reward that no proof has claimed.

**Input counters.** A watcher whose config names the deployment's `InputProof` also judges each
checkpoint's input counters, as [input counters](#input-counters) defines them. Its copy holds the
counts behind each checkpoint's inputs digest. The watcher judges a checkpoint once its copy has
passed the checkpoint's sequence number, and only where the stored digest is its copy's.

For each source, the watcher reads the contract that `InputProof.sourceOf` names, through the same
quorum. It then applies the rules of the three proofs:

- a count past the contract's count, or a hash other than the contract's;
- an event left out for longer than the allowed lag;
- a count below that of the checkpoint before it of the same epoch, turn and position.

The watcher judges each checkpoint when its copy first holds the counts, and again once the
checkpoint's block is final. It reads what the vault stored again until then, in turn within each
poll's reads. A checkpoint that a reorganisation posts again with other fields is therefore judged
on the new fields.

The watcher raises Critical `watch_inputs_false` for each fault, naming the sequence number, the
epoch, the source and the kind. It raises it until a final block shows that the vault no longer
holds the checkpoint, or that a strike has struck its epoch.

When the watcher holds a posting's digest without the counts behind it, it raises Warning
`watch_inputs_unjudged`. The watcher keeps its progress at that checkpoint's block and reads the
vault's events again from there at every poll. The checkpoint settles on chain as usual.

With a `[prove]` section, the watcher keeps each checkpoint that the vault accepts with `InputProof`.
It sends one transaction at each poll that finds new checkpoints, and that transaction keeps up to 64
of them. The next poll's transaction keeps the rest. It skips a checkpoint whose challenge window has passed, which no strike refuses.

The watcher then submits a proof of each fault, one for each signer epoch at a time. A proof that
can pay goes through a commitment, as a fault proof's does. The watcher commits only once a majority
of its providers show the checkpoints that the proof reads kept. A proof of a checkpoint that names
no turn goes at once.

**How it submits a proof.** Before the watcher submits a pair that can pay, it commits to the pair
and to the recipient that its config names. `FaultProof` pays a strike only when the strike's block
number is later than the commitment's block number. On Arbitrum, the block number that a contract
reads is the number of the Ethereum block that the chain follows. That number advances about every
12 seconds.

The watcher waits until a majority of its providers show the commitment in a block. It sends the
strike once the block number that a contract reads is later than the commitment's.

A pair that holds a seal, or a frame that no chain point signs, cannot pay. The watcher sends the
strike of a pair that cannot pay at once, with no commitment.

The watcher reads what each transaction did through a majority of its providers, never from one
provider's receipt. It raises Critical `watch_proof_submitted` for each of its strikes that takes
effect.

**Rewards and restarts.** The watcher keeps each pair that it struck until the strike's block is
final. If a reorganisation undoes the strike or its claim, the watcher strikes again. Once the
reward is due, the watcher calls `FaultProof.settle`, which pays the reward to its recipient. The
watcher tracks the reward until a final block shows it paid.

Each transaction is kept on disk before it is sent. A restart finds each kept transaction on chain,
or sends the same signed transaction again. A pair whose strike would revert is kept on disk too,
and tried again after a restart.

The watcher raises Warning `watch_balance_low` while its account holds less ETH than the `[prove]`
section's `min_balance`.

Known limits:

- The watcher opens no price challenge. With an `[availability.challenger]` section, it
  challenges a range of the log that the operator has not served, and bonds that challenge, as
  [Holds and availability challenges](#holds-and-availability-challenges) describes. With a
  `[dispute]` section, it challenges a checkpoint whose root its replay does not reach, and bonds
  that challenge, as [The replay dispute game](#the-replay-dispute-game) describes.
- An alert that the watcher does not prove is acted on only as fast as the person who reads it. That
  person can submit a proof or a challenge, or ask the guardian to pause withdrawals and retire the
  signing key.
- A checkpoint over commands that nobody serves gives the watcher no conflict by itself. The watcher
  needs another artefact of the same signer epoch that conflicts with it at that sequence number,
  such as a head, a checkpoint entry or a seal. Without one, the checkpoint is left to an
  availability challenge.
- A false root over the true history, signed once, conflicts with no other artefact. As
  [Fault proofs](#fault-proofs) describes, it is left to a replay dispute.
- The watcher looks for new conflicts among the newest 4,096 signed heads and as many client
  answers, which it holds in memory and reads back from disk at a start. It finds none with an older
  one, although it keeps each on disk. It holds the stream's frames in memory alone. A pair that it
  has already taken keeps its artefacts, whatever the memory holds.
- A strike invalidates a false checkpoint only while that checkpoint is not settled, as
  [The challenge window and the cap](#the-challenge-window-and-the-cap) describes. Once it is
  settled, withdrawals and claims proven against the checkpoint can pay, and a strike no longer
  invalidates it.
- A strike's gas limit is at least 18 million gas. A provider accepts a strike only while the
  watcher's account can pay that limit at the strike's fee cap. A strike that the account cannot pay
  for does not land, and the watcher raises Critical `watch_proof_failed`.
- A checkpoint posted through another contract carries its signed form only in an internal call's
  input. The watcher reads that input from a provider's call trace, `debug_traceTransaction`. If
  none of its providers offers traces, the watcher cannot prove with such a checkpoint, and raises
  Critical `watch_proof_failed`.
- An alert needs a watcher that is running, a copy that has the log, and providers that tell the
  truth. A majority of the configured providers that lie about the chain makes the watcher miss a
  fault. So does a copy fed only by an operator that withholds its log.
- The watcher raises only the Warning `watch_log_missing` for a copy that cannot get a posting's
  commands, or receives them too slowly. The Warning comes once the copy has waited `log_grace`, a
  setting in the watcher's configuration that is 2 minutes by default. The Warning comes at once
  when the copy is still short of the commands at the [set time](#holds-and-availability-challenges)
  by which the copy must hold them.
- A watcher that is catching up slowly, as after a restart, can find an honest checkpoint short and
  challenge it. The operator then pays the gas to publish the range, and the challenger loses its
  bond.
- Inside a gap that the copy took from chain, a checkpoint whose entry the gap lacks has an
  unauthenticated seal link, points root, epoch and assignment. The copy can take that entry only
  while its last instruction is at the checkpoint's sequence number. Once the copy has passed it, the
  Warning stays open while the vault holds the checkpoint.
- After a gap, the copy asks the operator's stream to start at the gap's last instruction, as after
  any other. An operator that will not serve that instruction leaves the copy to its archive and to
  further challenges.
- A history that the signing key publishes, and that replays to its own roots, is a log like any
  other. The watcher replays it, and finds nothing to compare it with. The watcher does not check
  whether its inputs, prices and mirrored events are the world's.
- The watcher compares each posted checkpoint with the replay at the checkpoint's own sequence
  number. It uses the log's checkpoint entry, or the root that the replica takes as it passes that
  sequence number.
- A sequence number that the replay has passed with no entry, and that the watcher was not asked for
  in time, shows no root. The watcher then raises `watch_root_mismatch`, naming that sequence
  number.
- The watcher checks the latest head that `LogHeads` holds at each poll, and heads that the stream
  carries. A head that the copy has passed by more than 65,536 commands is no longer retained, and
  is not checked.
- It does not check the venue prices.
- It proves a version 2 answer or frame only against another signed artefact at its sequence number.
- Of the frames that its own stream carries, it holds only those that a chain point signs. It
  drops the rest.
- It holds the stream's frames, and the client lines described above, in memory, the latest 4,096
  histories they name. It lets go of a client line that its copy agreed with without writing it. A
  restart before another history meets them loses the stream's frames, and reads the lines again.
- A client's file emptied while the watcher is stopped, or named anew, loses the lines held from it
  that the copy had not agreed with. The watcher warns of an emptied file at its start.
- A trading server that cannot serve version 2 frames is followed on version 1 for ten minutes at a
  time. The watcher holds none of its frames meanwhile.
- Without `InputProof` in its config, it does not judge the input counters. With it, the watcher
  judges a checkpoint only where its copy holds the counts behind the stored digest. A checkpoint
  whose digest is not the copy's raises `watch_checkpoint_mismatch` alone, and is left to a replay
  dispute.
- The watcher judges a fall against the checkpoint it holds before it under the same epoch, turn and
  position. It holds the last 16 checkpoints of each of the last 256 assignments, in memory, so a
  restart forgets them. It holds counts only for checkpoints whose digest its copy holds, and the
  engine's counts never fall. A false checkpoint whose counts fall below an earlier one's therefore
  shows a digest other than the copy's, and the watcher proves it by another rule or not at all.
- A keep costs gas at each poll that finds new checkpoints, whether or not any fault is found.
- Every start replays the whole copy, which takes hours at a month of launch flow. The data
  directory holds the copy on the host that runs it.
- A host that alters the copy changes what the watcher replays only after a start, since a start
  replays the copy that it holds. An alteration that the seal chain does not continue is rejected.

## Parameter votes

While votes govern, these change only by a proposal that the rotation set passes on the
`ParameterVote` contract, with more than two thirds of its snapshotted weight:

- the governed parameters;
- listings;
- the toxicity score's weighting;
- closing spread cap adoptions;
- corporate actions;
- protocol activation;
- the access policy, which a vote can record only in a log that holds none.

The engine mirrors passed proposals from finalised events. It rejects the operator's own
instructions for them, including the operator's notices.

The trading server mirrors them only from a vote contract whose `schedule()` is the configured
schedule. Once the schedule's governance record names a vote contract, it mirrors them only from
that one, as [fault proofs](#fault-proofs) describes for the fault proof contract.
`GET /v1/operators` marks the open proposals unavailable while the configured vote contract is not
the one that the record names.

The vote contract itself takes proposals and votes only while the registry names its schedule. Once
the timelock moves the registry to another schedule, the old vote contract therefore takes none.

A vote is weighed by the weight that its set snapshotted. The constructor therefore rejects a window
longer than the staking cooldown. No member can unstake, withdraw and still vote on a proposal that
is open.

Votes govern only while a rotation set with members applies, since only its members can propose.
The operator keeps its instructions, within their limits, in two periods:

- from rotation's start until the first set takes effect;
- while an empty set applies.

A drawn turn keeps votes governing from its boundary until an installation.

Each mirrored staking frontier carries the registry's turn state at that finalised block, read
through the custody quorum. That state includes a drawn turn that has yet to start.

The vote contract carries no limits. The engine holds each voted change to each field's validation,
and to these limits:

- the close-out level within 50% either side of its launch value;
- closing spread caps lowered only, and kept at or above the market's launch closing charge;
- each spread band between its launch rate and twice that rate, each margin rate at or above its
  launch rate, and no stress level's size multiplier below 1x;
- each toxicity score tier within 50% either side of its launch value, with the markout floors
  fixed;
- the base profit fee between its launch value and 50% above it;
- the fee curve at or above its launch curve at every holding time, reaching its base rate within 30
  minutes at most;
- the launch volume tiers, with no threshold or day divisor below its launch value, and no
  best-price share above it;
- each tier's spread between its launch spread and twice it;
- for each launch house loss threshold, a stress level at its launch level or higher whose house
  loss threshold is no more than the launch value;
- each tier's margin floor at or above its launch value;
- each tier's order limit and request rate named, and at or below its launch value where the launch
  values set one;
- each tier's fee discount, financing discount and emissions boost at or below its launch value;
- loosened price rules within the launch rules, and corporate limits no looser than their launch
  values;
- a corporate action within those limits, except for the limit on a dividend's share of the
  reference price and the notice for a split;
- each market's minimum take profit and stop loss distance between its launch value and twice it.

Known limits:

- No other range applies. Members holding more than two thirds of the weight can therefore set any
  other parameter to any valid value after seven days' notice. A normal change applies only to the
  parameters or market on which it passed.
- A fast-path proposal applies at once, but only as a restriction that moves fields towards lower
  risk. It lapses at the recorded lifetime, at most seven days. Another fast-path vote for the same
  instruction renews it.
- A fast-path margin raise is limited only by each band's validation. It can therefore close out
  leveraged positions at once, with no notice.
- The trading server sequences a normal change once its notice has run. A host that withholds
  instructions can therefore delay the change, as it delays any instruction.
- A voted access policy that a member's configuration does not name stops that member's trading
  server from starting on the log. Every member therefore moves to a release whose configuration
  names the policy before it is proposed, as for an instruction that a release added.
- In a log that holds rotation sets when votes first govern by set, rotation counts as on until the
  first mirrored staking frontier.
- A schedule may keep no record, or its record may be unfilled by the timelock. The configured vote
  contract is then checked only against its own `schedule()` answer, as for the fault proof
  contract.

## Development settings

The development settings exist for local testing, and make no security claims of their own. They are
these:

- the mock enclave, mock custody and mock prices;
- `POST /v1/dev/deposit`, which the trading server serves only with mock custody;
- the browser verifier's `verifyMockAttestation`, which reads a mock attestation and reports it as
  one.

A weakness in them is in scope if a production configuration can reach it. It is also in scope if
whoever runs an attested enclave can switch them on.

A production configuration uses hardware attestation and on-chain custody. It also uses live prices
and signed requests. A `production` build rejects every mock provider. Every request that acts for
an account requires its signature, whatever the providers.

The development configurations name a published signing key for the mock enclave, which real
attestation rejects. [`config/test-keys.toml`](../config/test-keys.toml) lists every key whose
private key the repository publishes, including the development operator's ML-DSA-65 key. A trading
server whose enclave is not the mock rejects each of them as its operator key or screening source.
