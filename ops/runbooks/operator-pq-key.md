<!-- prose-check -->
# The operator's ML-DSA-65 key

Use this runbook to create the operator's ML-DSA-65 key, name it in a configuration, sign with it,
back it up, restore it and replace it. It also covers signing with the operator's other key on a
Ledger. The steps use the shell variables that [Variables](reference.md#variables) sets up.
Commands, configuration keys and output call a running trading server a node.

The operator's administrative key is a pair. The first half is a secp256k1 key, which signs with
ECDSA as an Ethereum wallet does, and whose public key `operator.public_key` names. The second half
is an ML-DSA-65 key, the post-quantum signature scheme that FIPS 204 standardises, whose public key
`operator.pq_public_key` names.

Once the log records the ML-DSA-65 key's id, the engine applies an
administrative instruction only when it carries a valid signature from each half. A quantum
computer that recovered the secp256k1 key from its public key therefore still could not sign one.

- [Know before you start](#know-before-you-start)
- [Generate the key](#generate-the-key)
- [Name the key in a configuration](#name-the-key-in-a-configuration)
- [Sign with the key](#sign-with-the-key)
- [Back up the key](#back-up-the-key)
- [Restore the key](#restore-the-key)
- [If the key or its passphrase is lost](#if-the-key-or-its-passphrase-is-lost)
- [Rotating to a replacement key](#rotating-to-a-replacement-key)

## Know before you start

- **The key's id** is the keccak-256 hash of its 1,952-byte public key. The log records the id, and
  each instruction carries the public key beside its ML-DSA-65 signature.
- **When the log records the id.** A trading server whose configuration names
  `operator.pq_public_key` records the id when it activates protocol V108, in the same batch of
  instructions. V108 cannot activate before the id is recorded.
- **What the recording waits for.** The trading server records the id only beside its
  configuration's own address, and only while no rotation is pending. It therefore waits for a
  pending rotation to take effect first. It also lets any election, installation or turn that has
  come due take effect first, with an instruction of its own.
- **Daily turns and votes.** The trading server never records the id while the log runs daily turns.
  Where votes govern activations and no daily turns run, it records the id right before the passed
  vote's V108 activation applies. A new log records the id with the operator at genesis.
- **A configuration without the key.** A configuration that names no ML-DSA-65 key activates no
  protocol version above V107. Staging's configurations name none, so its members sign with the
  secp256k1 key alone.
- **The release configurations.**
  [config/release/production.toml](../../config/release/production.toml)
  and [production-node.toml](production-node.toml) name a placeholder, marked `REPLACE`, which the
  deployment's own key replaces.
- **The id stays.** No instruction or chain event removes it. Only `rotate-operator` moves it, and
  only to another pair, as [Rotating to a replacement key](#rotating-to-a-replacement-key)
  describes.
- **Elections, installations and daily turns hand over a pair.** In protocol version V111 and later,
  the registry names every admin key as a pair. A candidate registers its admin key's address and
  ML-DSA-65 key together, and the timelock's `installOperator` names both. An election, an
  installation or a turn then hands the whole pair to its candidate's admin key.
- **An election, installation or turn that names an address alone.** An election, installation or
  turn that the log mirrored in versions up to V110 names an address alone. So does a turn from a
  rotation set adopted in those versions.
- **The rejection.** In V108 and later, the engine rejects an election, installation or turn that
  names another address alone when it comes due, and keeps the current pair. It raises a Warning:
  `election_refused`, `installation_refused` or `turn_refused`. [Alerts](alerts.md) says what to do
  for each.
- **What a rejection leaves.** The candidate seated before a rejected election keeps its seat, its
  share and its time in office. A rejected installation still ends the drawn turns and unseats the
  elected candidate, as the registry does on chain. The operator's share then follows the operator's
  address until an election seats a candidate.
- **Signing before the log records the id.** Until the log records the id, the engine takes the
  secp256k1 signature alone and rejects an ML-DSA-65 signature. `engine admin` and the workers read
  `pq_key_id` from `GET /v1/operator` before each instruction, and sign with the ML-DSA-65 key only
  once it is set.
- **What the pair signs.** Both halves sign every administrative instruction, including those of the
  benchmark and binary options workers. They also sign every secrets bundle, and the admissions that
  the operator signs, as [Deliver secrets and sign admissions](#deliver-secrets-and-sign-admissions)
  describes.
- **What a start checks.** The trading server will not start, with `log_recovery_failed`, in three
  cases:
  - on a log that records another id than its configuration names;
  - on a log past V107, under a configuration that names no ML-DSA-65 key;
  - under a configuration that names one, on a log that runs daily turns and records no id.

## Generate the key

Use this procedure before a configuration first names the key, and to make the new key in
[Rotating to a replacement key](#rotating-to-a-replacement-key).

`engine admin pq-keygen` makes a random 32-byte seed, from which the key derives, and stores it
encrypted under a passphrase that you choose. The passphrase derives the encryption key through
scrypt, which takes 256 MiB of memory and about a second, and AES-256-GCM encrypts the seed. The
file also holds the public key and its id in clear, so that a configuration and a rotation can read
them without the passphrase. A wrong passphrase and an altered file are rejected alike.

1. Choose a passphrase of at least 12 characters.

2. Write the key file on the administrative workstation.

   **Changes the live system.** The owner must approve the key, because it signs for the operator
   once a configuration or a rotation names it.

   ```shell
   $ENGINE admin pq-keygen operator-pq.json
   ```

   The terminal asks for the passphrase twice, without echo. To read it from a file instead, put
   `--pq-passphrase-file <file>` before `pq-keygen`, where `<file>` holds the passphrase on its
   first line.

   The command writes `operator-pq.json` readable by you alone, and will not overwrite a file that
   exists. It prints three lines: where it wrote the file, the key's id after `ML-DSA-65 key id:`,
   and the line `pq_public_key = "…"` that a configuration's `[operator]` table takes. It rejects a
   passphrase shorter than 12 characters, and two entries that differ.

3. Back up the file and the passphrase before anything names the key, as
   [Back up the key](#back-up-the-key) describes.

## Name the key in a configuration

Use this procedure to make a deployment's log record the key.

**A deployment that runs daily turns names the key from its log's genesis.** The rotation sets of a
log that records no id name their members' admin addresses alone. If the id were recorded, the
engine would therefore reject every turn to another member.

A trading server whose configuration names the key therefore will not start on a log that runs
daily turns and records no id, and names this section. Such a deployment starts a new log, with a
registry and schedule whose admin keys are pairs (V111). Every member's configuration names the key
from that log's genesis.

1. Add the line that `pq-keygen` printed to the configuration's `[operator]` table, beside
   `public_key`.

2. Deploy the configuration. For a new log, follow
   [First deployment](deploy-and-rollback.md#first-deployment). For a running log, the configuration
   makes a new release, which
   [Upgrade to a new release](deploy-and-rollback.md#upgrade-to-a-new-release) installs. Each step
   there names the approval that it needs.

3. For a running log, deliver the secrets bundle again as soon as the new release starts, signed
   with both halves, as [Deliver secrets](key-recovery.md#deliver-secrets) describes with
   `--pq-key-file`. The new release rejects the running release's bundle, which the secp256k1 key
   alone signed. Until the delivery, it holds on its delivery listener, and `secret_missing` says
   that the bundle is signed with the ECDSA key alone.

4. Once the trading server sequences, confirm that its log has activated V108:

   ```shell
   curl -sf $API/v1/benchmarks | jq -r .protocol_version
   ```

   The command prints `v108`, or a later version. V108 activates only after the log records the
   id, so from then on every administrative instruction needs both halves.

## Sign with the key

### Set up the Ledger

The secp256k1 half signs on a Ledger, through the device's Ethereum app. For a development trading
server, and for the workers that [Run the workers](#run-the-workers) describes, other sources can
hold it instead. Those are a key file, passed with `--key-file` or named by `OPERATOR_KEY_FILE`, or
the key in `OPERATOR_KEY`.

1. Build `engine` with Ledger support:

   ```shell
   cargo build --release -p engine-node --features production,ledger
   ```

   On Linux, a build with the `ledger` feature needs libudev. The enclave image is built without
   the feature, because the enclave never signs as the operator.

2. Connect the Ledger, unlock it, and open its Ethereum app. In the app's settings, turn on blind
   signing. The app signs the operator's typed data from two hashes, which it shows, and will not
   sign them while blind signing is off.

`engine admin --ledger` reads the key at the derivation path `m/44'/60'/0'/0/0`. Give another path
with `--ledger-path`. The command will not sign when the Ledger's key there is not the key that
`operator.public_key` names.

### Sign an administrative instruction

1. Name the key file for the shell:

   ```shell
   export OPERATOR_PQ_KEY_FILE=<key file>
   ```

   `<key file>` is the file that `pq-keygen` wrote. `--pq-key-file <key file>`, before the
   command, does the same for one call.

2. Send the instruction, with `--ledger` before the command.

   **Changes the live system.** The runbook that calls for the instruction names its approval.

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN --ledger <command>
   ```

   The terminal asks for the key file's passphrase. The command then prints a line that begins
   `confirm on the Ledger: domain hash`, with the domain hash, the message hash and the derivation
   path, and the Ledger shows the same two hashes.

3. Confirm on the Ledger only when both hashes match the printed line.

   **The device shows only the two hashes, not the instruction, so check the command on the
   workstation before you confirm.** The domain hash depends only on the deployment's chain and
   vault, so it is the same for every signature that the operator makes for one deployment. Note it
   at your first signature, and check it each time.

   The command prints the signed instruction, then the events that it produced. The instruction has
   applied when the events end with `admin_applied`.

If the command fails, it names the cause:

| Message | Cause and what to do |
| --- | --- |
| `the config names the operator's ML-DSA-65 key (operator.pq_public_key), which signs every command` | No key file is named. Set `OPERATOR_PQ_KEY_FILE`, or pass `--pq-key-file`. |
| `the passphrase is wrong, or the file was altered` | Type the passphrase again. If it still fails, restore the file, as [Restore the key](#restore-the-key) describes. |
| `the ML-DSA-65 key … is not the operator's ML-DSA-65 key` | The file holds another key than the configuration names. After a rotation, add `--rotated`, as [Rotating to a replacement key](#rotating-to-a-replacement-key) describes. |
| `the key is not the operator key` | The Ledger's key at the derivation path is not `operator.public_key`. Check the device and `--ledger-path`. |
| `declined on the Ledger` | You declined on the device. Nothing was sent. |
| `the Ledger answered status 0x…` | Unlock the Ledger, open its Ethereum app, and turn on blind signing. |
| `this build of engine has no Ledger support` | Build `engine` with the `ledger` feature, as [Set up the Ledger](#set-up-the-ledger) describes. |

### Run the workers

The benchmark worker and the binary options worker sign unattended, so neither can ask for a
passphrase or wait for a Ledger. Each runs as a service of its own with `OPERATOR_KEY_FILE`, as
[Companion processes](deploy-and-rollback.md#companion-processes) describes. Once the configuration
names `operator.pq_public_key`, give each worker the key file and its passphrase as well:

```shell
OPERATOR_PQ_KEY_FILE=<key file>
OPERATOR_PQ_PASSPHRASE_FILE=<passphrase file>
```

`<passphrase file>` holds the passphrase on its first line. `OPERATOR_PQ_PASSPHRASE` can hold the
passphrase itself instead. Make both files readable by the worker's user alone.

**A worker's host then holds both halves of the operator's key and the passphrase, so whoever
controls that host can sign as the operator.** Guard that host as closely as the Ledger and the
backups of the key file.

### Deliver secrets and sign admissions

`deliver-secrets` signs a secrets bundle with both halves, with the same key flags as an
instruction, and [Deliver secrets](key-recovery.md#deliver-secrets) gives the procedure.

The enclave rejects a bundle signed with ECDSA alone when the operator that it expects has an
ML-DSA-65 key id. Before the trading server has recovered its log, that operator is the one that the
attested configuration names. Afterwards, it is the pair that the log records, or the pair of a
rotation that is due. A bundle signed with ECDSA alone is taken only for an operator without an id.

A bundle moved to a new release is held to the operator that the new release's configuration names,
in the same way. Without `--pq-key-file`, a key file signs the bundle as the release before signs
one. That release can therefore read it after a rollback. On a Ledger, the bundle is typed data,
which only this release reads.

`sign-admission` signs with both halves when you pass the key file with `--pq-key-file`. A holder of
the enclave's keys requires both halves in two cases:

- the key that answers for the successor is a turn's admin key, or the operator's key that the
  registry names, with an ML-DSA-65 id beside it. The registry names such an id in protocol version
  V111 and later;
- the key that answers for the successor is the operator key that the holder's log records with that
  key's ML-DSA-65 id, as in an upgrade while rotation is off.

[Admit your enclave for a take](operator-candidate.md#admit-your-enclave-for-a-take) gives the
procedure.

## Back up the key

Use this procedure as soon as `pq-keygen` has written a file, and again after every replacement.

**If every copy of the key file, or the passphrase, is lost, no one can sign an administrative
instruction or a rotation with the current pair again. In versions up to V110, no election,
installation or turn can name a new key either.**
[If the key or its passphrase is lost](#if-the-key-or-its-passphrase-is-lost) describes what
follows.

1. Copy the key file to at least two places that do not share a failure.
2. Keep the passphrase in at least two places, each apart from every copy of the key file. The key
   file is useless without the passphrase, and anyone who holds both holds the key.
3. Test each copy, as [Restore the key](#restore-the-key) describes, before you rely on it.

## Restore the key

Use this procedure when the workstation's copy of the key file is lost or damaged, and to test a
backup.

1. Copy the key file back from a backup, and make it readable by you alone:

   ```shell
   chmod 600 operator-pq.json
   ```

2. Check that the file holds the configured key. The file holds the public key in clear, so no
   passphrase is needed:

   ```shell
   jq -r .public_key operator-pq.json
   ```

   The output is the value of `operator.pq_public_key` in `$CONFIG`.

3. Check that the passphrase opens the file. `sign-admission` signs offline and sends nothing, so
   sign an admission for the zero address, whose key no enclave holds, and delete the file that it
   writes:

   ```shell
   ZERO32=0x0000000000000000000000000000000000000000000000000000000000000000
   $ENGINE admin --config $CONFIG --ledger --pq-key-file operator-pq.json sign-admission \
     --release $ZERO32 --key 0x0000000000000000000000000000000000000000 --pq-key-id $ZERO32 \
     --out restore-check.json
   rm restore-check.json
   ```

   The command asks for the passphrase and for confirmation on the Ledger. It prints a line that
   begins with the Ledger's address, followed by `and ML-DSA-65 key` and the key's id, which is the
   `key_id` in the file. If it ends with `the passphrase is wrong, or the file was altered`, restore
   from another copy.

**How to tell it is resolved.** Step 2 shows the configured public key, and step 3 prints the key's
id.

**When to escalate.** If no copy opens, follow
[If the key or its passphrase is lost](#if-the-key-or-its-passphrase-is-lost).

## If the key or its passphrase is lost

Use this section when no copy of the key file opens, or when no one knows its passphrase. Losing the
secp256k1 key on the Ledger, with no copy of its seed, has the same effect.

Every administrative instruction needs both halves of the current pair, and so does
`rotate-operator`. While operator rotation is off, the log is therefore left with no key that can
sign an administrative instruction.

In protocol version V111 and later, the timelock's `installOperator` names a new pair. The
installation hands the log's key to it when it comes due, as
[When no standby qualifies](standby.md#when-no-standby-qualifies) describes. While rotation is on,
the next election or turn to another candidate hands over that candidate's pair.

For clients, trading, deposits and withdrawals go on, because none of them needs an administrative
instruction. No market can be listed or changed, and no status notice can be set. The benchmark
worker can sign no rates, so a restart that finds a daily rollover unpaid holds the trading server,
as [The benchmark worker](deploy-and-rollback.md#the-benchmark-worker) describes. The binary
options worker can set no volatility level, and no secrets bundle can be delivered.

1. Try every backup of the key file and the passphrase, as [Restore the key](#restore-the-key)
   describes.
2. If none opens, call the owner at once. **Do not restart the trading server. A start that finds
   a daily rollover unpaid waits for a benchmark snapshot, which nothing can now sign.**

## Rotating to a replacement key

Use this procedure to replace the ML-DSA-65 key, the secp256k1 key or both, while you still hold
both halves of the current pair. If the key file and its passphrase may both be known to someone
else, rotate at once.
Neither half signs anything alone, so the other half protects the log until the rotation takes
effect.

`rotate-operator` names the new pair: an address and the new ML-DSA-65 key's id. The rotation
takes effect seven days after it is logged, and the old pair then signs nothing. The address can
stay the same, which replaces only the ML-DSA-65 key. The engine rejects `rotate-operator` while
operator rotation is on, and while daily turns name the operator.

Until the log records the operator's id, a rotation names an address alone. `engine admin` and the
trading server both reject `--new-pq-key-file` then, and nothing reaches the log.

1. Write the new key file, as [Generate the key](#generate-the-key) describes, to a new path such
   as `operator-pq-new.json`, and back it up before step 2.

2. Sign the rotation with the current pair.

   **Changes the live system.** The owner must approve the rotation.

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN --ledger \
     rotate-operator <address> --new-pq-key-file operator-pq-new.json
   ```

   `<address>` is the address of the current secp256k1 key, to keep it, or the new key's address
   to replace it as well. The command asks for the new file's passphrase, or reads it from the first
   line of `--new-pq-passphrase-file <file>`. It opens the file, and checks that the key signs.

   It will not name a key that does not open, so a rotation never names a key that you cannot
   use. It signs with the key file that `OPERATOR_PQ_KEY_FILE` names, which is the current one,
   and asks for that passphrase too.

3. Confirm the pending rotation:

   ```shell
   curl -sf $API/v1/operator | jq .pending_rotation
   ```

   The output shows the address, the new key's id in `pq_key_id`, and an `effective_at` seven days
   later. Check that `pq_key_id` is the id that `pq-keygen` printed. The current pair keeps
   signing until `effective_at`.

4. From `effective_at`, sign with the new key file and `--rotated`, which holds the signature to the
   keys that you give instead of to the configuration's:

   ```shell
   $ENGINE admin --config $CONFIG --node $API --pin $PIN --ledger --rotated \
     --pq-key-file operator-pq-new.json <command>
   ```

   Point each worker's `OPERATOR_PQ_KEY_FILE` and passphrase at the new file, add `--rotated` to its
   command line, and restart it.

5. Name the new key in the configuration, as
   [Name the key in a configuration](#name-the-key-in-a-configuration) describes, and, if the
   rotation named a new address, its public key in `operator.public_key`. The configuration makes a
   new release. When the rotation keeps the address, deploy that release before `effective_at`.

   While the rotation is pending, a start under the new configuration is the rotation's successor.
   Once the rotation applies, a start under the old configuration is rejected, because it names
   another ML-DSA-65 key for the address that the log records.

   **Keep the old key file and its passphrase until that release runs.** Until the trading server
   has recovered its log, a restarted enclave takes a secrets bundle only from the pair that its
   attested configuration names, which is the old pair.

**If the new key file is lost before `effective_at`.** Sign another rotation with the current pair,
naming a key that you hold. It replaces the pending one, and its seven days start again. After
`effective_at`, follow
[If the key or its passphrase is lost](#if-the-key-or-its-passphrase-is-lost).

**How to tell it is resolved.** After `effective_at`, `pending_rotation` reads `null`, and an
instruction signed with the new key file applies. Once the release from step 5 runs, `engine admin`
signs with the new file without `--rotated`.

**When to escalate.** If the engine rejects the rotation, the command ends with
`Error: the engine rejected the command:` and the reason. A reason that names an election or an
installation means that only that handover moves the key. Call the owner with the reason.
