<!-- prose-check -->
# Run a watcher

This page shows how to start a watcher with the watcher image that each release publishes, from a
short config file and one command.

A watcher replays the trading server's public log and checks every checkpoint that the trading
server posts on chain. A checkpoint carries a state root, a fingerprint of the whole state, which
the trading server signs. The vault, the contract that holds the deposits, accepts each checkpoint.
A watcher is how a false checkpoint is noticed without anyone replaying the log by hand. Anyone can
run one, and it holds none of the operator's keys.

## What a watcher does

The watcher builds its own copy of the log from the public archive and the trading server's signed
stream. It replays the copy, and compares every checkpoint that the vault accepts with the replay.
It also compares every log head, the newest position in the log that the trading server posts to
the `LogHeads` contract.

When something does not match, the watcher posts an alert to your webhook. A Critical alert means
one of two things. Either a checkpoint or a log head does not match the log, or the watcher has
stopped checking, for example because its providers do not agree. A Warning means that something
needs your attention soon, such as a low balance or an operator that the watcher cannot follow.

With the key of a funded account of its own, the watcher also proves what it finds. A proof is two
signed records of one signing key that cannot both be true, such as two checkpoints with different
state roots at the same sequence number. The watcher submits the proof to the deployment's
`FaultProof` contract.

The contract then strikes the false checkpoints, which means that the vault no longer holds them
and pays nothing against them. Each checkpoint also records how many events the trading server has
read from each of the deployment's contracts. Where the deployment has an input proof contract,
which checks those counts, the watcher also proves each checkpoint whose counts the chain
contradicts.

Where the deployment has an `Availability` contract, the watcher checks its copy against every range
of the log that is published on chain. With the key of a second account, the watcher also challenges
a range that the operator has not served. The trading server must then publish that range on chain
before a deadline, or the checkpoint is struck. A challenge posts a bond in USDC.

With the key of another account, the watcher also answers challenges. A third of the way to a
challenge's deadline, the watcher publishes the range from its own copy of the log if the trading
server has not.

Every 30 seconds, the watcher signs a status. The status says whether the watcher keeps up with the
log, which checkpoint last matched its replay, and whether each of its checks works. The watcher
signs it with a key of its own, the status key, which it makes at its first start.

With `listen` set, the watcher serves its status over HTTPS. The trading server and any web page can
then read the status and check its signatures. The deployment's operators list the watcher by the
status key's address and ML-DSA-65 key id, which `--check` prints.

A replay dispute challenges a checkpoint whose state root the log does not produce. The challenger
and each defender play a game on chain that narrows the dispute down to one step, and a
zero-knowledge proof of that step decides it. No replay dispute game is deployed yet, so no watcher
can take part in a replay dispute today.

Once a game is deployed, a watcher started from the short config still takes no part. A watcher
whose config is written in full can take part through a `[dispute]` section, from a third account,
as [the watcher runbook](../ops/runbooks/watcher.md#replay-disputes) shows. The runbook says what a
game costs when no one proves its last step.

A release's watcher does not prove a disputed step. The prover image proves one on a separate
machine, as [Proving a replay dispute's step](proving.md) describes.

## What it costs

- **A host apart from every trading server,** on another provider's network where possible. The
  replay holds the whole engine state in memory, as a trading server does. At launch scale, the
  trading server and a copy of its state take about 1.2 GiB of memory, and its machine has 4
  vCPUs. Give the watcher's host at least that much, with room for the state to grow.
- **Disk for the copy of the log.** At the projected launch flow, the log grows by about 5.6 GB a
  day. The watcher does not prune its copy.
- **Three or more RPC providers** for the deployment's chain, run by different companies. Each must
  serve `eth_getLogs` over 1,000 blocks in one request, the range that the release's configurations
  set. Each must also serve the vault's event logs back to the block that deployed the vault. At the
  watcher's poll of every 5 seconds, each provider receives about 300,000 requests a day.
- **Gas, for a watcher that proves.** Before it submits a proof, the watcher commits to the proof's
  recipient in an earlier transaction, which takes about 46,000 gas. The proof itself takes about
  4.2 million gas, and collecting the reward takes about 83,000 gas. On Arbitrum, each transaction
  also pays a charge for its data on Ethereum.
- **ETH held for a proof's gas limit.** A provider accepts the proof's transaction only while the
  account holds enough ETH for its gas limit of at least 18 million gas. Fund the account for two
  proofs at that limit, at twice the chain's usual gas price.
- **Gas for each checkpoint,** where the deployment has an input proof contract. A watcher that
  proves stores each new checkpoint with that contract, so that a later proof can read it. Storing
  two checkpoints takes up to about 127,000 gas. The trading server posts a new checkpoint only
  once the chain has finalized the one before it, which on Arbitrum One takes tens of minutes.
- **A bond, for a watcher that challenges.** A challenge posts a bond of $5,000 at launch. The bond
  doubles after each lost challenge, for 30 days, up to $40,000. Fund the second account with USDC
  for that maximum and with ETH for gas. A challenge is lost when the trading server publishes the
  range in time, and its bond then pays the publisher and the operator. A challenge that the
  trading server does not answer in time gets its bond back, with the operator's self-bond.
- **Gas, for a watcher that answers challenges.** Publishing a range of 1 MiB takes about 21
  million gas. Fund the account with about 0.05 ETH. The watcher pays its own gas when another
  publisher finishes the range first.
- **A machine for replay disputes.** A replay dispute's proof needs a machine with more than 37.4
  GiB of memory. The cost of a proof on cloud machines has not been measured.

[The watcher runbook](../ops/runbooks/watcher.md#what-it-costs-and-needs) gives the figures behind
these costs.

## How rewards are paid

The operators take turns at running the trading server, and each turn names the operator in
charge. A reward is the whole self-bond, in MONKEY, of the operator whose turn the two signed
records name. An operator's self-bond is the MONKEY that the operator stakes to be eligible for
turns.

The first proof that claims the reward moves the self-bond into the `FaultProof` contract. The
watcher's commitment to its recipient comes in an earlier block than the proof, so a copy of the
proof pays the copier nothing.

The contract holds the reward for one challenge window, 60 minutes in production. The watcher then
asks the contract to pay the recipient. A proof pays nothing in some cases, for example when its
records name no operator's turn, or when the operator has no self-bond.

## Getting the image

Each release publishes the image as `engine-watcher.tar`, an OCI archive, with an attestation. The
release manifest, `release.toml`, records the image's digest as `image` in its `[watcher]` table.
The digest is the SHA-256 of the image's OCI manifest. A staging pre-release, whose tag ends in
`-rc.<N>`, publishes `release-staging.toml` in place of `release.toml`.

The following commands check the archive's attestation and print two digests. The first is the
digest of the image in the archive, and the second is the digest that the release manifest records:

```shell
gh attestation verify engine-watcher.tar --repo monkey-trading/engine --deny-self-hosted-runners \
  --signer-workflow monkey-trading/engine/.github/workflows/release.yaml \
  --source-ref refs/tags/v<version>
tar -xOf engine-watcher.tar index.json | jq -r '.manifests[0].digest'
grep -A1 '^\[watcher\]' release.toml
```

`<version>` is the release's number, such as `0.1.0`. These commands need `gh` 2.49 or later and
`jq`. **If the two digests differ, do not load the archive.** Otherwise load it into Docker:

```shell
docker load -i engine-watcher.tar
```

Docker prints `Loaded image: engine-watcher:latest`.

Run the newest release's image. A newer `engine` replays every older log, but an older one cannot
read the instructions of a protocol version that it does not know, and stops following.
[Moving to a new release](#moving-to-a-new-release) shows how to start the watcher again from a new
release's image.

The image holds the `engine` binary from the release's enclave image. It also holds the release's
configurations of the trading server, which give each deployment's contracts, operators and
archive. The image runs on Linux on x86_64. Anyone can rebuild it from the release's tag with
Docker, `buildx`, `cpio` and `jq`:

```shell
git checkout v<version>
scripts/build-image.sh out/image
scripts/build-watcher-image.sh out/image out/watcher
sha256sum out/watcher/engine-watcher.tar
```

The third command prints the image's digest, which must be the one in the release manifest. The
last command prints the archive's SHA-256. It must be the one that the release's
`engine-watcher.SHA256SUMS` gives for `engine-watcher.tar`, so that the whole archive, and not only
its index, is the one the tag builds.

## Configuring it

Make a directory for the watcher. It holds the config file, the account's key, the status key and the
copy of the log, so put it on a disk with room for the log. The status key, in
`data/status-key.json`, is a secret, and only its owner may read it.

For a watcher that proves, create an account for the watcher alone and write its key to a file
that only you can read:

```shell
umask 077
cast wallet new --json > watcher.json
jq -r '(.data // .)[0].private_key' watcher.json > watcher.key
jq -r '(.data // .)[0].address' watcher.json
test -s watcher.key && rm watcher.json
```

The fourth command prints the account's address, which you fund with ETH on the deployment's
chain. The commands need `cast` from Foundry 1.8 or later. If `watcher.key` is empty, the commands
keep `watcher.json`, and you copy the key from it by hand. For a watcher that challenges, create a
second account the same way, with `challenger.key` in place of `watcher.key`. For a watcher that
answers challenges, create another account with `responder.key`.

**Never use an operator's key or a trading server's key here.** The watcher does not start with a
proving key that the vault records as a signing key, or that the operator registry names as an
operator's admin key. It checks the challenging and answering keys only against its other keys.

Write `watcher.toml` in the same directory:

```toml
providers = [
  { name = "first", rpc_url = "https://<first provider's RPC URL>" },
  { name = "second", rpc_url = "https://<second provider's RPC URL>" },
  { name = "third", rpc_url = "https://<third provider's RPC URL>" },
]

[alerts]
critical = { url_env = "WATCH_CRITICAL_URL" }
warning = { url_env = "WATCH_WARNING_URL" }

[prove]
key_file = "watcher.key"
```

- `providers` lists your RPC providers for the deployment's chain, with any API key in the URL.
- `[alerts]` names the environment variables that hold your webhook URLs. The watcher posts each
  alert to the URL as JSON. A Critical route is required.
- `[prove]` names the account's key file. Leave the section out and the watcher proves nothing.
  `recipient = "<address>"` in `[prove]` sends rewards to another address, such as a wallet whose
  key is not on the watcher's host. Rewards otherwise go to the account itself.
- `[challenge]`, with `key_file = "challenger.key"`, makes the watcher challenge a range that the
  operator has not served, from the second account.
- `[respond]`, with `key_file = "responder.key"`, makes the watcher publish a challenged range that
  the trading server has not published, from the account that answers.
- The watcher does not start when two of these sections name the same account. With none of
  `[prove]`, `[challenge]` and `[respond]`, the watcher only posts alerts.

These optional settings change the defaults:

- `deployment = "staging"` watches another deployment of the release. The default is
  `production`.
- `data_dir` sets the directory for the copy of the log, `data` by default. The watcher keeps its
  pending alerts in its `alerts` directory.
- `min_balance = "<ETH>"` under `[prove]` sets the balance below which the watcher warns. The
  default is 0.05 ETH.
- `metrics = { listen = "<address:port>" }` moves the metrics listener. The default is
  `127.0.0.1:9465`, inside the container.
- `listen = { address = "0.0.0.0:<port>", certificate = "<file>", key = "<file>" }` serves the
  watcher's signed status over HTTPS at `GET /v1/status`. Without `listen`, the watcher signs its
  status and serves it to no one.
- `pq_key_id = "<key id>"` gives the id of the operators' ML-DSA-65 key, as
  `engine verify-attestation` prints it. ML-DSA-65 is a post-quantum signature scheme, and the
  trading server signs its stream with such a key beside its signing key. Only a vault that stores
  no key ids needs the setting, and the watcher stops at its start with an error that says so.

Each of these settings but `min_balance` goes at the top of `watcher.toml`, above `[alerts]`.

For `listen`, the certificate and key are PEM files of a certificate that browsers trust, for the
name that the operators list the watcher under. Put both files in the watcher's directory and give
their paths relative to it, since the container sees only that directory.
[The watcher runbook](../ops/runbooks/watcher.md#publish-its-status) gives the listener's other
settings.

## Starting it

Set the webhook URLs in your shell, then check the config from the directory that holds it:

```shell
export WATCH_CRITICAL_URL='<critical webhook URL>' WATCH_WARNING_URL='<warning webhook URL>'
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/watch" \
  -e WATCH_CRITICAL_URL -e WATCH_WARNING_URL engine-watcher --check
```

The check reads nothing from the network. It prints the chain and vault, the operators the watcher
follows, the contracts it checks, and the accounts it proves, challenges and answers from. It exits
with an error that names the problem when the config is wrong.

The check also prints the status key's address and key id, and where the watcher serves its status.
The first check makes the status key in the data directory.

This command starts the watcher, and restarts it when it stops or the host restarts:

```shell
docker run -d --name watcher --restart unless-stopped --user "$(id -u):$(id -g)" -v "$PWD:/watch" \
  -e WATCH_CRITICAL_URL -e WATCH_WARNING_URL engine-watcher
```

For a watcher with `listen`, add `-p <port>:<port>` to the command, with the port that `listen`
gives, so that the trading server can reach the status.

`docker logs -f watcher` shows its progress. A fault in the config, a webhook variable, the metrics
listener or the data directory stops the watcher before it can post an alert. Such a fault appears
only in the logs. A fault after that point, such as a vault that stores no key ids, sends the
Critical alert `watch_stopped`. Docker starts the watcher again each time it exits, so the fault
repeats until you run `docker stop watcher`.

These commands stop the watcher, and start it again once you have fixed `watcher.toml`:

```shell
docker stop watcher
docker start watcher
```

Docker gives a container its environment when it creates the container. After you change a webhook
URL, stop and remove the container with `docker stop watcher` and `docker rm watcher`. Then run the
`docker run -d` command above again.

The watcher logs `the copy is open` once its copy has been fetched and replayed. At the projected
launch flow, a month of the log takes about ten hours to replay. The watcher then logs
`the vault's checkpoint matches the replay` for each checkpoint that it checks.

The trading server signs its stream with the vault's current signing key, and with that key's
ML-DSA-65 key. The watcher reads the signing key's address and the ML-DSA-65 key's id from the
vault, and follows a new key when the vault moves to one.
[The watcher runbook](../ops/runbooks/watcher.md#alerts) says what each alert means and what to do.

## Moving to a new release

When a new release is published, check its image as [Getting the image](#getting-the-image) shows.
Then load it, and check your config with the new image. Set the webhook URLs in your shell, and run
the check from the directory that holds the config:

```shell
docker load -i engine-watcher.tar
export WATCH_CRITICAL_URL='<critical webhook URL>' WATCH_WARNING_URL='<warning webhook URL>'
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/watch" \
  -e WATCH_CRITICAL_URL -e WATCH_WARNING_URL engine-watcher --check
```

Once the check passes, stop and remove the running container, and start the watcher from the new
image. `docker stop` lets the watcher deliver the alerts it has already logged before it exits:

```shell
docker stop watcher
docker rm watcher
docker run -d --name watcher --restart unless-stopped --user "$(id -u):$(id -g)" -v "$PWD:/watch" \
  -e WATCH_CRITICAL_URL -e WATCH_WARNING_URL engine-watcher
```

The directory keeps the copy of the log, so the new watcher fetches only what the operators have
added since. It replays the whole copy before it follows again.
