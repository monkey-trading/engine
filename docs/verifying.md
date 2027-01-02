<!-- prose-check -->
# Verifying the trading server

This page shows how anyone can check the trading server without trusting whoever runs it. Each check
runs from a clone of this repository. The [README](../README.md) shows how to build the `engine`
binary and run a local server. The replay and signed-answer checks run against that server. The
enclave check also needs a published release, and none has been published yet. The archive check
needs a server with a public certificate, and the watcher needs a chain.

## The log

Replay applies every instruction in a log with this repository's code, and checks the state
fingerprint and signature at each checkpoint. If a server reports a state that its own log does not
produce, replay exposes the difference.

```shell
cargo run -p engine-node -- replay --log data/dev/log
```

The log calls each recorded instruction a command. Replay prints
`verified: <n> commands, <n> checkpoints, final root 0x…`, followed by the keys that signed the
checkpoints. With `--attestation`, `--release` and `--processor`, as in [The enclave](#the-enclave),
replay also requires every checkpoint to be signed by a key that the verified attestation names.

A log can lack instructions that its operator published on chain, in answer to a watcher's
challenge. Its directory may then lack whole segments that its manifest still lists.

Replay takes those instructions from the ranges that a watcher kept, with
`--published <the watcher's data directory>/published`. With `--custody-config <config>` and
`--signer`, it reads them from chain instead, when the config has an `[availability]` section. From
chain, it takes only the ranges whose checkpoint the vault still holds.

Replay prints a `gap:` line for each span that it took in this way. A span can lack a checkpoint
entry at either edge: just before its first instruction, or right after its last. The line names
each such entry that the instruction after that edge proves.

The span's instructions are checked by their seals and by any checkpoint after them. The span's
other entries, such as its post-quantum seals, stay missing. Replay in ranges from daily snapshots
takes no such span, so it needs a log that lacks no segment.

## The archive

A running server publishes its log's archive, so the whole log can be replayed from the server's
URL. The log is stored in segments, files of consecutive instructions that a manifest lists.

Replay downloads only the completed segments that the manifest lists, so it stops short of the
segment that the server is still writing. It checks each segment against its manifest line before it
replays the log. It downloads each segment from the server, or from the public storage bucket that
keeps the older ones, as
[the log archive runbook](../ops/runbooks/log-archive.md#how-the-archive-works) describes:

```shell
cargo run -p engine-node -- replay --log https://<server>
```

`<server>` is the server's public hostname. Its TLS certificate must be issued by a public
certificate authority, as it is on a server configured with `[api.tls.acme]`. The download goes to
the system's temporary directory, which `TMPDIR` sets, and needs room for the whole log.
`engine exit-proof --log` and `engine carry --log` take the same URL.

A server redirects the download of a segment that it no longer holds to the bucket. The command then
reads each later segment from the bucket first. It reads a segment from the server when the bucket
lacks that segment.

The bucket stores the log in ranges of 10,000 sequence numbers, whose boundaries need not match the
segments' boundaries. The command rebuilds each segment that it reads from the bucket out of those
ranges, and checks the segment against its manifest line. The bucket may lack a range, or may not be
reachable for it. From that range on, the command asks the server first, and asks the bucket again
only for a segment that the server does not serve.

The bucket alone holds the log up to the vault's latest checkpoint. You can therefore replay the log
and build exit proofs with no server running, using the commands in
[Read the log from the bucket alone](../ops/runbooks/log-archive.md#read-the-log-from-the-bucket-alone).

## The vault's checkpoints

A checkpoint is only as good as the log behind it. Anyone can run `engine watch`, outside any
enclave and with no key, to replay the operator's log as it is published. It raises the Critical
alert `watch_root_mismatch` when a checkpoint that the vault accepted does not match the replay.

A log head is a pair of values: the sequence number of the server's newest instruction, and a
running digest of every instruction up to that one. The server signs each log head and posts it on
chain. The watcher also compares each log head that the `LogHeads` contract holds with the replay.
It raises the Critical alert `watch_head_mismatch` when one does not match.

A watcher can also hold two signed records from one signing key that cannot both be true. If its
config names an account of its own, it submits them on chain as a proof. The proof can pause the
vault's withdrawals, and it can pay a reward to a recipient that the config names.

With an account for challenges, the watcher also challenges a range of the log that nobody has
served it. Its copy of the log then takes the range that the operator publishes on chain. To run a
watcher, use this command:

```shell
cargo run -p engine-node -- watch --config <config>
```

`<config>` names the chain, the vault, three or more RPC providers and the operators to follow.
[config/watch.toml](../config/watch.toml) is a config for a local chain. The watcher accepts that
config only when it runs with `--allow-mock`. That option also lets the watcher read plain HTTP from
a loopback address, and accept a server certificate without checking it.
[Running a watcher](../ops/runbooks/watcher.md) says what a watcher costs and needs.

## The enclave

The attestation shows which code holds the signing key.

```shell
curl -sk https://127.0.0.1:8080/v1/attestation > attestation.json
cargo run -p engine-node -- verify-attestation --attestation attestation.json \
  --release release.toml --processor Genoa
```

`release.toml` is the manifest that each [release](../image/README.md#release) publishes.
`--processor` names the product under which AMD's key distribution service issues the host's
certificates. It is `Milan`, or `Genoa` for a Genoa, Bergamo or Siena host.

The launch measurement is the hash of the image that the processor started. The quote is the report
that the processor signs, which the attestation carries. The check passes only when AMD's
certificate chain signed the report, and the report meets every condition that
[the image's README](../image/README.md#attestation) lists.

Among those conditions, the launch measurement must match the release's image. The report must also
bind the signing key, the id of the enclave's ML-DSA-65 key, the id of its encryption key, and a
configuration that the release lists. The encryption key is the key to which clients wrap their
requests. Anyone can [rebuild the image](../image/README.md) to confirm its measurement.

`release.toml` comes with each published release, and a fresh clone has none. With a release's
manifest, the command run against the local server prints
`the quote is not an SEV-SNP attestation report; a mock quote never verifies`. The local server
simulates its enclave, so its quote never verifies.

## The replay dispute's guest

A replay dispute settles a checkpoint whose state root the published commands do not produce. Its
last step is a proof made by the release's guest, a program that runs one step of a command with the
trading server's own code. The release's `release.toml` pins the guest's program hash in its
`[guest]` table, and the vault's operator registry records the same hash for the release.

Anyone can rebuild the guest from the release's tag and print its program hash. The scripts need
Git, curl, tar, unzip and rustup, and they download SP1's toolchain and `protoc`, each checked
against its SHA-256:

```shell
git checkout v<version>
rustup toolchain install "$(scripts/pinned-rust.sh)" --profile minimal
scripts/build-guest.sh out/guest
scripts/build-guest-host.sh target/guest-host
target/guest-host/release/engine-guest program out/guest/engine-guest
```

`<version>` is the release's number, such as `0.1.0`. The last command prints the program hash.

The release builds on Linux on x86_64 with the pinned toolchain, and a build there produces the same
`engine-guest` file, whose program hash is the one in `release.toml`. The build also runs on macOS on
Apple silicon, but it gives another program hash. A build there runs the guest, but it is not the
release's program. Check a release's recorded hash on Linux on x86_64.
[guest/README.md](../guest/README.md) shows how to run the guest on a log's steps.

## A signed answer

Each answer carries two signatures, an ECDSA signature and a post-quantum ML-DSA-65 signature, and
verifies only with both. The local server runs on chain 31337 with the zero vault address. The
following commands send a request with a fresh challenge and verify the answer against the address
and the ML-DSA-65 key that the attestation names:

```shell
API=https://127.0.0.1:8080
CHALLENGE=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
curl -sk -D headers -o body -H "X-Engine-Challenge: $CHALLENGE" $API/v1/markets
cargo run -p engine-node -- verify-response \
  --signer "$(jq -r .enclave_address attestation.json)" --attestation attestation.json \
  --chain-id 31337 --vault 0x0000000000000000000000000000000000000000 \
  --challenge $CHALLENGE --path /v1/markets --headers headers --body body
```

The final command prints
`verified: status 200, signed by 0x… and ML-DSA key 0x… at <time> ms, log head seq <seq>`. The time
is the server's clock when it answered, in milliseconds since the Unix epoch. The last number is the
sequence number of the latest instruction the server had recorded in its log.

[Verifying an answer](api.md#verifying-an-answer) gives the error for an answer whose body has
changed. Against a live server, take the `--signer` address and the ML-DSA-65 key from an
attestation that you have verified with `engine verify-attestation`, never from the server's answer.

**A signature cannot prevent someone between you and the server from delaying an answer, or from
sending your request to the server first. Before you treat an order or withdrawal as rejected,
request your account from `GET /v1/accounts/{address}` with a new challenge, and confirm the
rejection from the server's signed answer.**
