<!-- prose-check -->
# Enclave image

This directory builds the reproducible confidential virtual machine image in which the trading
server runs on an AMD SEV-SNP host. SEV-SNP encrypts the virtual machine's memory so that the host
cannot read or alter it. The trading server's virtual machine is called its enclave.

This page has these sections:

- [Build](#build)
- [Variants](#variants)
- [Attestation](#attestation)
- [Boot on an SEV-SNP host](#boot-on-an-sev-snp-host)
- [Testing](#testing)
- [Release](#release)
- [License](#license)

The image consists of a Linux kernel, an initramfs that holds the static `engine` binary, and the
OVMF firmware that boots them. Anyone can rebuild the image from a tagged commit and obtain the same
bytes, and therefore the same launch measurement. The launch measurement, or launch digest, is the
hash of the image that the processor records as it launches the enclave.

An attestation report, which the processor signs, carries the launch measurement. The enclave
address is the address of the key that signs the server's checkpoints and withdrawals. A checkpoint
is the server's signed commitment to its state, which it posts to the vault's checkpoint store. The
server's report binds the launch measurement to a bundle of four values:

- the server's enclave address;
- the SHA-256 of its configuration file;
- the hash of its TLS key;
- the hash of its ML-DSA-65 public key.

The image comes in two variants, described under [Variants](#variants). The production variant
rejects the simulated enclave, custody and price providers that the `dev` variant can run on.

The image boots as an SEV-SNP guest with Secure TSC on an AMD EPYC 8224P host, an OVHcloud
Advance-5. Secure TSC keeps the host from altering the guest's timestamp counter, which the guest's
clock reads. On that host, each guest of the `dev` variant serves an attestation report. The report
carries the launch digest in that variant's `measurement.json`, and binds the bundle that the server
serves.

The browser verifier is the `engine` command-line tools' attestation and signature checks, compiled
to WebAssembly for use in a web page. A release is the image built from a tagged commit, the browser
verifier, the configurations that the trading server runs with and a manifest, as
[Release](#release) describes. A release's firmware floor is the lowest firmware and microcode
security versions that it accepts for a processor.

On the EPYC 8224P host, `engine verify-attestation` verifies each `dev` guest's report up to AMD's
root, against a release with no firmware floor.

The EPYC 8224P host's firmware is below the floor that the release configurations set for its
processor, so a release at that floor rejects the reports of that host's guests. The production
variant launches on the same host, and rejects the simulated providers before it serves a report.
[SEV-SNP host](../ops/runbooks/sev-snp-host.md) records what that host reports.

## Build

You need Docker with buildx. On a machine that is not x86_64, Docker emulates amd64, and the build
is much slower.

```shell
scripts/build-image.sh out/image
```

The script builds the production image from the commit at `HEAD`. It builds from `git archive` of
that commit, so uncommitted changes never reach the image. It sets `SOURCE_DATE_EPOCH` to the
commit's time. `--ref <tag or commit>` builds another commit, `--variant dev` builds the
development variant, and `--no-cache` disables Docker's build cache. The script writes these files
into the output directory:

| File | Contents |
| --- | --- |
| `vmlinuz` | Linux 6.18 LTS, built from `x86_64_defconfig` plus [kernel.config](kernel.config). It has the SEV-SNP guest support and configfs-tsm built in, and no loadable modules, CPU frequency scaling, debugger or drivers for devices the image does not use. |
| `initramfs.cpio.gz` | [init](init), busybox and the static `engine` binary |
| `OVMF.fd` | The `AmdSevX64` firmware, which checks the kernel, initramfs and command line against hashes in the launch, so that the measurement covers all three |
| `measurement.json` | The SEV-SNP launch digest, the guest shape it assumes (vCPU count and type, guest features, VMM and kernel command line), and the guest policy a verifier requires |
| `SHA256SUMS` | The SHA-256 of the four files above |

The [Dockerfile](Dockerfile) pins every input:

- base images by digest;
- Debian packages by a snapshot date;
- the kernel source and the Rust musl standard library by SHA-256;
- edk2 by commit;
- Rust crates by `Cargo.lock`;
- `sev-snp-measure` by hash, in [requirements.txt](requirements.txt).

Every download runs under [retry](retry), which repeats it up to five times over about four minutes.
A brief outage of a source therefore does not fail the build. `scripts/check-image-retry.sh` checks
that every download in the Dockerfile runs under `retry`, and that the Rust build stays `--frozen`.
CI builds the image twice, on separate runners, and fails if the two `SHA256SUMS` files differ.

The commit time enters the kernel and every initramfs entry, so every release has its own launch
digest, even one that changes only documentation. A verifier therefore takes the digest from that
release's own `measurement.json`.

## Variants

The default `production` variant builds `engine` with the `production` feature. That build rejects
a simulated enclave, custody or price feed, and an API without a certificate from an ACME authority,
whatever the configuration says. The `dev` variant leaves the feature off, so it can run on
simulated custody and prices without a chain or live venues. The `dev` variant has a different
measurement, but it launches with the same guest features and kernel command line.

[The enclave guest](../docs/enclave.md) describes what the guest takes from the host and how it
keeps the host from altering the rate of its clock.

## Attestation

`GET /v1/attestation` returns the attestation report, its 64 bytes of report data, the bundle that
the report data commits to, and two public keys in base64. One is the enclave's ML-DSA-65 key, and
the other is its X-Wing encryption key. Bytes 0 to 32 of the report data are the SHA-256 of the
bundle, and bytes 32 to 64 are zero. The bundle is 169 bytes long:

| Bytes | Content |
| --- | --- |
| 0..21 | The ASCII domain tag `engine.attestation.v3`, which identifies this layout |
| 21..41 | The enclave address that signs checkpoints and withdrawals |
| 41..73 | The SHA-256 of the configuration file, as `sha256sum config.toml` prints it |
| 73..105 | The SHA-256 of the DER SubjectPublicKeyInfo of the API's TLS certificate, which clients pin |
| 105..137 | The keccak-256 of the enclave's 1,952-byte ML-DSA-65 public key, whose signature every API answer carries |
| 137..169 | The keccak-256 of the enclave's 1,216-byte X-Wing encryption key, which clients wrap their requests to |

An earlier release attests a bundle under the tag `engine.attestation.v2`, which holds only the
first five rows, 137 bytes. `engine verify-attestation` accepts it and reports no encryption key. A
bundle under the tag `engine.attestation.v1` holds only the first four rows, 105 bytes, and
`engine verify-attestation` rejects it.

The chip's certificate, the VCEK, is the certificate whose key signs the attestation report.
`engine verify-attestation` accepts a report only when all of the following hold:

- the report is of version 3 to 6, names the VCEK as its signing key, and names a processor of
  CPUID family 19h (Milan, Genoa, Bergamo or Siena);
- the report's signature verifies against the VCEK, and that certificate's chain leads to an AMD
  root compiled into the binary;
- the report's CPUID family, model and stepping, the VCEK's product name, and the product line that
  AMD's root and intermediate are named for all identify one CPU model;
- the release lists that model, and `--processor` names its product line;
- the release's `guest_features` include SNPActive and SecureTSC;
- the guest policy at offset `0x08` equals the release's `policy`. The policy keeps debugging and
  the migration agent disabled, and the launch measurement does not cover it;
- the reported firmware and microcode security versions are at or above the release's minimum for
  that CPU model. AMD numbers these versions per model, so the same number on another model can
  lack the fixes that the minimum stands for;
- the launch measurement at offset `0x90` equals the release's `launch_digest`;
- the report data at offset `0x50` is the SHA-256 of the served bundle followed by 32 zero bytes,
  and the bundle names a configuration file that the release lists.

A simulated report never verifies.

A client that may call only the server's origin, such as a web page, cannot reach AMD's key
distribution service. The server therefore relays the chip's certificate chain and revocation list
at `GET /v1/attestation/collateral`, and `engine verify-attestation --collateral <file or URL>`
verifies from them.

The relay adds no trust, because the verifier checks every certificate up to the root that it pins,
and every date on its own clock. A server that relays other bytes can make a verifier reject the
report, but cannot make it accept a chain that AMD did not issue. The documentation of
`crates/node/src/verify/refresh.rs` gives the relay's limits and its refresh schedule.

## Boot on an SEV-SNP host

The host needs:

- SEV-SNP enabled in its firmware, on a processor that reports Secure TSC (CPUID Fn8000_001F_EAX
  bit 8);
- a KVM host kernel that offers Secure TSC to SNP guests, such as Linux 6.18;
- a QEMU whose `sev-snp-guest` object has the `secure-tsc` property. QEMU's 11.2.0 release
  candidates have it, and no release up to 11.1.3 does. QEMU's commit
  [`a26f9b975d5c`](https://gitlab.com/qemu-project/qemu/-/commit/a26f9b975d5c) implements the
  property.

[SEV-SNP host](../ops/runbooks/sev-snp-host.md) sets up such a host, checks it with
`scripts/snp-host-check.sh`, and launches the image with `scripts/snp-launch.sh`, which builds the
command below from `measurement.json`.

The launch flags must match `measurement.json`. The flags below launch the image on an EPYC 8224P
host under QEMU `v11.2.0-rc2`, with 4 vCPUs of type `EPYC-v4` and `iommu_platform=on` on every
virtio device. The guest's report then carries `measurement.json`'s launch digest.

`cbitpos`, the position of the encryption bit in a page-table entry, is 51 on Milan and later
processors. KVM sets the guest's TSC frequency to the host's, unless `tsc-frequency` names another.
The guest kernel rejects virtio devices without `iommu_platform=on`.

The guest takes two disks. The data disk, the first, holds the configuration as `config.toml`. The
log disk, the second, is mounted at `/data/log` and holds the log alone. Otherwise, writes by the
other stores on the data disk would delay each sync of the log to disk.

Configuration keys call a running trading server a node, as the first key below does. In
`config.toml`:

- `node.listen` is `0.0.0.0:8080` and `tee.provider` is `"configfs_tsm"`;
- `tee.processor` names the product under which AMD's key distribution service issues the host's
  certificates. It is `"Milan"` on a Milan host, and `"Genoa"` on a Genoa, Bergamo or Siena host.
  The server does not start without it, and relays no certificate for another product;
- `[[tee.cpu_models]]` lists the release manifest's `cpu_models`, entry for entry;
- `node.log_dir` is `/data/log`, the log disk's mount point;
- `history.dir`, `alerts.outbox.dir`, `custody.evm.cursor_path` and `tee.sealing.dir` are under
  `/data`;
- for the production variant, `[api.tls.acme]` names the API's domain, and the host forwards its
  port 443 to the guest's port 8080 for the authority's validation. The `dev` variant accepts
  simulated custody and feeds and needs no `[api.tls.acme]`.

The trading server accepts a peer enclave's report only from a CPU model that `[[tee.cpu_models]]`
lists, at or above that model's minimum security versions. It checks a peer's report in a handover
of the keys between releases, in a vouch for a standby key, and in a check of the log.

A standby key is a key that another operator's enclave keeps ready to take over, and a vouch is a
signed approval of it. [Standing as an operator candidate](../ops/runbooks/operator-candidate.md)
describes the handover, the vouch and the log check.

The first boot creates new keys and seals them, so its data disk carries `/data/new-key`. Sealing
encrypts a key so that only the same release, on the same processor and in the same release
generation, can open it. A release generation is a counter in the vault that each change of the
current release raises, so a key sealed before the change no longer opens.

In the commands below, `node.toml` is the configuration described above, and the image's files are
in the current directory. The commands need `mke2fs`, `jq` and the QEMU above:

```shell
mkdir disk && cp node.toml disk/config.toml && touch disk/new-key
mke2fs -t ext4 -d disk data.img 1G
mke2fs -t ext4 log.img 1G

qemu-system-x86_64 -enable-kvm -cpu EPYC-v4 -smp 4 -m 4G -nographic -no-reboot \
  -machine q35,confidential-guest-support=sev0 \
  -object sev-snp-guest,id=sev0,policy=0x30000,cbitpos=51,reduced-phys-bits=1,kernel-hashes=on,secure-tsc=on \
  -bios OVMF.fd -kernel vmlinuz -initrd initramfs.cpio.gz \
  -append "$(jq -r .cmdline measurement.json)" \
  -drive if=none,id=data,format=raw,file=data.img \
  -device virtio-blk-pci,drive=data,disable-legacy=on,iommu_platform=on \
  -drive if=none,id=log,format=raw,file=log.img \
  -device virtio-blk-pci,drive=log,disable-legacy=on,iommu_platform=on \
  -netdev user,id=net0,hostfwd=tcp::8080-:8080 \
  -device virtio-net-pci,netdev=net0,disable-legacy=on,iommu_platform=on,romfile=
```

The command above forwards only the API's port, 8080. `[tee.sealing.handover]` and
`[tee.sealing.secrets]` configure the handover and secrets listeners. Connections to those listeners
must reach the guest from each peer's own address, for example over a bridged tap device. The
listeners count connections per address, and `hostfwd` shows every peer as one address.

The following commands read the policy, launch digest and report data from the server's report,
without checking its signature. They need `curl`, `jq` and `xxd`:

```shell
curl -sk https://localhost:8080/v1/attestation > attestation.json
jq -r .quote attestation.json | cut -c3- | xxd -r -p > report.bin
xxd -p -s 0x08 -l 8 report.bin
xxd -p -s 0x90 -l 48 report.bin | tr -d '\n'
xxd -p -s 0x50 -l 64 report.bin | tr -d '\n'
jq -r .bundle attestation.json | cut -c3- | xxd -r -p | sha256sum
```

The first `xxd` prints `0000030000000000`, the policy `0x30000` in little-endian order. The second
prints the `launch_digest` from `measurement.json`, and the third prints the report data without its
`0x` prefix. The last command prints the SHA-256 of the bundle, which equals the first 32 bytes of
the report data.

## Testing

`scripts/check-image.sh out/image` runs the checks that need no SEV-SNP hardware, and needs
`qemu-system-x86_64`. It boots the image under plain QEMU, with `config/dev.toml` on its data disk
and an empty log disk. It boots QEMU's default firmware, because the `AmdSevX64` firmware loads a
kernel only in an SEV-SNP launch. The check passes only when each variant behaves as follows:

- A production image rejects the simulated providers, and powers off.
- A `dev` image serves an attestation whose bundle matches its report data, and serves TLS under the
  key that the bundle names. It also rejects a log directory outside `/data`.

## Release

A release has six parts:

- the image, built from a tagged commit of `main`, with the watcher image that runs its `engine`;
- the browser verifier, built from the same commit;
- the replay dispute's guest and the prover image that holds it, built from the same commit;
- the protocol papers, as PDFs built from the same commit;
- the configurations that the trading server runs with;
- a manifest that ties them together.

The release workflow, [release.yaml](../.github/workflows/release.yaml), builds them and publishes
them as a GitHub release. Its files are these:

| File | Contents |
| --- | --- |
| `vmlinuz`, `initramfs.cpio.gz`, `OVMF.fd`, `measurement.json`, `SHA256SUMS` | The production image, as [Build](#build) describes |
| `engine-watcher.tar`, `engine-watcher.digest` | The watcher image, which runs the image's `engine` as a watcher, as an OCI archive that `scripts/build-watcher-image.sh` builds, and the image's digest ([Run a watcher](../docs/watching.md)) |
| `engine-watcher.SHA256SUMS` | The SHA-256 of the watcher image's archive and digest |
| `engine_verify_bg.wasm`, `engine_verify.js`, `engine_verify.d.ts`, `engine_verify_bg.wasm.d.ts`, `package.json` | The browser verifier's npm package, which `scripts/build-wasm-verifier.sh` builds |
| `engine-verify.SHA256SUMS` | The SHA-256 of the browser verifier's files |
| `engine-guest`, `engine-guest.program` | The replay dispute's guest, which `scripts/build-guest.sh` builds, and its program hash, which `engine-guest program` prints ([guest/README.md](../guest/README.md)) |
| `engine-prover.tar`, `engine-prover.digest` | The prover image, which proves a step of a replay dispute with the guest, as an OCI archive that `scripts/build-prover-image.sh` builds, and the image's digest ([Proving a replay dispute's step](../docs/proving.md)) |
| `engine-guest.SHA256SUMS` | The SHA-256 of the guest, its program hash, the prover image's archive and the image's digest |
| `whitepaper.pdf`, `specification.pdf` | The protocol papers, which `scripts/build-papers.sh` builds ([papers/README.md](../papers/README.md)) |
| `papers.SHA256SUMS` | The SHA-256 of the protocol papers |
| `production.toml`, `staging.toml`, `staging-b.toml`, `staging-c.toml` | The configuration of each deployment and operator. Each is a file in [config/release/](../config/release), followed by `config/benchmark-publishers.toml` and `config/production-genesis.toml`. |
| `release.toml` | The manifest that `engine verify-attestation` checks a production attestation against |
| `release-staging.toml` | The manifest for staging's configurations, whose CPU floor is lower than production's |

The configurations hold no credentials, only the names of the secrets that the operator delivers.
Each operator candidate's configuration is a file of its own in `config/release/`, beside
production's.

Production runs on Arbitrum One. Staging runs each release for 24 hours before production does.
Three operator guests on the SEV-SNP host take daily turns on Arbitrum Sepolia, with contracts of
their own, and each has its own configuration. Configurations whose `[[tee.cpu_models]]` tables are
identical, and differ from production's, are pinned together by one manifest of their own. That
manifest is named after the first of them, as `release-staging.toml` is.

`release.toml` takes the launch digest, policy and guest features from `measurement.json`, the CPU
models from the production configuration's `[[tee.cpu_models]]`, and the hash of each configuration
that takes those models. `release-staging.toml` has the same form, with staging's models and its
configurations' hashes:

```toml
format = 2                   # the manifest format; a manifest without it is refused
name = "v0.1.0"              # the release this manifest verifies
launch_digest = "0x…"        # measurement.json's launch_digest
policy = "0x30000"           # measurement.json's policy
guest_features = "0x201"     # measurement.json's guest_features: SNPActive and SecureTSC

[[cpu_models]]               # one per CPU model the release accepts: Siena (EPYC 8004) at launch
product_name = "Genoa"       # the productName its VCEK carries: Siena's names its product line alone
family = 0x19                # the CPUID family, model and stepping its reports carry
model = 0xA0
stepping = 0x02
minimum_tcb = { boot_loader = 0, tee = 0, snp = 0x1D, microcode = 0x1B } # AMD's floor for it

[config_hashes]              # the SHA-256 of each configuration that takes these models
"production.toml" = "0x…"
```

Set each model's `minimum_tcb` in the configurations' `[[tee.cpu_models]]` from AMD's latest
security bulletins for that model only. A verifier and a peer enclave of one deployment then accept
reports from the same CPU models, at the same minimum security versions. The workflow rejects
configurations of one vault whose tables differ. Accepting another CPU model is a new release, with
that model's own floor.

`--processor` takes the product under which AMD's key distribution service issues the host's
certificates. It is `Milan` for a Milan host, and `Genoa` for a Genoa, Bergamo or Siena host. Turin
is not supported.

### Make a release

1. Set every value that the release's configurations still mark with `OWNER` or `REPLACE`, in
   `config/release/` and `config/production-genesis.toml`. The workflow rejects a tag while any
   marker is left.
2. Choose a commit of `main` whose CI run passed. The run must be a push to `main`, the nightly run
   or a manual run, because only those run every job.
3. On that commit, run `scripts/dev-venue-load.sh --soak`. It runs the crypto feeds against the live
   venues for 30 minutes, dropping connections. It passes only if no market is without a price for
   longer than 10 seconds.
4. Run the workflow as a dry run on the commit:

   ```shell
   gh workflow run release.yaml -f commit=<sha>
   ```

   `<sha>` is the commit. The dry run builds and checks every file, and publishes nothing. It leaves
   the files in the run's `release` artifact, and shows the manifest and the release notes in the
   run's summary. It reports as warnings what would reject a tag, such as a commit that is not on
   `main` or a marker left in a configuration.
5. Tag the commit `v<MAJOR>.<MINOR>.<PATCH>`, starting at `v0.1.0`, and push the tag. Each tag needs
   the owner's approval. **A tag runs the release workflow stored in its own commit, so whoever may
   create a tag chooses the workflow that checks it. The repository's tag ruleset must therefore
   limit `v*` tags to the owner's account.**
6. The workflow rejects a tag that is not a `v` followed by three numbers. It also rejects a commit
   that is not on `main`, and a commit without a passing CI run of the kind that step 2 names. If it
   rejected the tag only because that CI run had not finished, wait for the run to pass. Then re-run
   the workflow run that the tag started.
7. The workflow then builds the production image with the watcher image, the browser verifier, the
   replay dispute's guest with its prover image, and the protocol papers. It builds each twice, on
   separate runners, and stops if any pair differs by a byte. It writes the configurations and the manifest,
   and gives every file a GitHub artifact attestation. It creates a draft release whose notes list
   the commits since the previous tag.
8. Review the draft, and publish it.

CI runs the same dry run on every pull request that changes the release's workflows, or the script
that writes the manifest.

### Make a staging pre-release

While production's configuration still carries markers, a tag `v<MAJOR>.<MINOR>.<PATCH>-rc.<N>`,
such as `v0.1.0-rc.1`, publishes a draft pre-release for staging. It follows the steps above, with
these differences:

- The workflow's gate, the job that checks the tag, applies the same rules to the commit and its CI
  run.
- The workflow rejects a marker left in a staging configuration's own file in `config/release/`
  (`staging.toml`, `staging-b.toml`, `staging-c.toml`), and ignores the markers in `production.toml`
  and in `config/production-genesis.toml`, which every configuration appends.
- The release holds the image, `measurement.json`, the watcher image, the browser verifier, the
  guest with its prover image, the protocol papers and their sums, each with an attestation. It
  also holds the three staging configurations and `release-staging.toml`. It holds no
  `production.toml` and no `release.toml`.
- GitHub marks the draft as a pre-release, so it is never shown as the latest release.

Staging runs a pre-release as it runs a release, and `gh attestation verify` checks its files as
below, with `--source-ref refs/tags/v<version>-rc.<N>`. For a tag without `-rc.<N>`, the workflow
keeps every rule above, and rejects a marker anywhere.

### Verify a release

Each file's attestation shows that the release workflow built it from the tag:

```shell
gh attestation verify vmlinuz --repo monkey-trading/engine --deny-self-hosted-runners \
  --signer-workflow monkey-trading/engine/.github/workflows/release.yaml \
  --source-ref refs/tags/v<version>
```

`<version>` is the release's number, such as `0.1.0`. The same command checks any other file of the
release. `sha256sum -c SHA256SUMS`, `sha256sum -c engine-watcher.SHA256SUMS`,
`sha256sum -c engine-verify.SHA256SUMS`, `sha256sum -c engine-guest.SHA256SUMS` and
`sha256sum -c papers.SHA256SUMS` check the image, the watcher image, the browser verifier, the guest
with its prover image, and the protocol papers against their sums.

A tag runs its own commit's release workflow, so also check, in a clone, that the tag's commit is on
`main`:

```shell
git fetch origin main --tags
git merge-base --is-ancestor v<version> origin/main && echo "on main"
```

The second command prints `on main` when the tag's commit is on `main`.

The attestation shows only where a file was built. Before you boot a release on a host, rebuild the
image from the tag on that host:

```shell
scripts/build-image.sh --ref v<version> --no-cache <dir>
diff <dir>/SHA256SUMS SHA256SUMS
```

`<dir>` is a new output directory. `diff` prints nothing when the builds match. **If the sums
differ, reject the release.**

`scripts/build-watcher-image.sh --ref v<version> <dir> <watcher dir>` then builds the watcher image
from the rebuilt image. The archive it writes, `engine-watcher.tar`, must have the SHA-256 that the
release's `engine-watcher.SHA256SUMS` gives, and its digest must be the one in
`engine-watcher.digest`.

A build of the browser verifier from the tag on another x86_64 Linux machine, with
`scripts/build-wasm-verifier.sh`, must produce `engine-verify.SHA256SUMS`.

In a checkout of the tag, `scripts/build-papers.sh <dir>` must write a `<dir>/SHA256SUMS` with the
same lines as the release's `papers.SHA256SUMS`. `<dir>` is a new output directory, and
`diff <dir>/SHA256SUMS papers.SHA256SUMS` prints nothing when the builds match.

A build of the guest from the tag on such a machine, with `scripts/build-guest.sh`, must produce the
same `engine-guest`. `engine-guest program` must then print the hash in `engine-guest.program`. In a
checkout of the tag, `scripts/build-prover-image.sh` on that `engine-guest` must then write the
digest in `engine-prover.digest`.

The `[guest]` table of `release.toml` names the program hash, the guest's SHA-256 and the prover
image's digest. Its `[watcher]` table names the watcher image's digest. The timelock records the
same program hash for the release in the operator registry's `ReleasePrograms` contract.

Each configuration's hash in `release.toml` is that of its files at the tag, for example:

```shell
git checkout v<version>
cat config/release/production.toml config/benchmark-publishers.toml \
  config/production-genesis.toml | sha256sum
```

### Put a release live

The steps below change the live system, and each needs its own approval.

1. Before the release goes live, publish a console build that pins this `release.toml`, beside the
   previous release's, and the browser verifier's SHA-256. The attestation binds the configuration
   file, so a console that does not pin the new manifest rejects the new server.
2. Have the deployment's multisig schedule the vault's
   `setCurrentRelease(<launch_digest>, <config_sha256>)` through its timelock. Use
   `measurement.json`'s 48-byte `launch_digest`, and the SHA-256 of the environment's
   configuration, which `release.toml` lists.
3. Execute the scheduled call once the timelock's delay has passed, and wait until the block that
   executed it is final. **From then on, the running release keeps processing commands, but would
   reject its own keys after a restart.**
4. Boot the new release's VM with the running release's `tee.sealing.handover.listen` address in
   `/data/predecessor`. When the new release takes office through an election in the operator
   registry, leave that file out. The new release then finds the outgoing operator's endpoint in the
   registry, and fetches the published log itself. An operator already in office that upgrades its
   own release keeps the file.
5. The running release checks the new release's report, and stops processing commands. It hands
   over the keys, and every log segment past the new release's last entry. The new release writes
   them to disk and confirms, and the running release then powers off.
6. If the transfer fails for any reason before the new release confirms it, the running release
   stays stopped and serves the next attempt, and the new release retries its start. The new release
   rejects a transfer that fails its checks before it sends the confirmation. **Do not shut the
   running release down at that point. Its own copy of the keys no longer opens, so after a shutdown
   it could not serve the next attempt.**
7. If the new release reports `handover_unconfirmed`, wait until the running release has powered
   off. Then start the new release again.
8. The old release's sealed copy of the keys stays on its disk, but never opens again. A server
   checks the vault's current release and its generation before it unseals its keys. **If the
   upgrade fixes a flaw in the old release, also replace the signing key, as
   [New keys](../ops/runbooks/key-recovery.md#new-keys) describes, because the old release has held
   it.**

To call the upgrade off after step 3, have the timelock make the running release current again.
Each call to `setCurrentRelease` starts a new release generation. The running release then hands its
keys to a fresh boot of itself, as in steps 4 and 5.

A configuration change is also a new release. The same image under another configuration has
another release identity, so it takes the keys through steps 2 to 5 with the new configuration's
hash.

A first deployment takes these steps:

1. Deploy the vault with a placeholder signing key.
2. Have the timelock make the release and its configuration current.
3. Boot with `/data/new-key`.

The server seals new keys and serves only `/v1/attestation` until the vault names the server's
address. Governance verifies that attestation before the timelock calls `setSigner`. The same
applies after a compromise, once the old sealed file has been deleted.

The attestation binds every byte of the configuration file, so the file holds no credentials. It
names its secrets instead. The operator delivers them into the attested enclave with
`engine admin deliver-secrets`, which first checks the enclave's report against the release's
manifest. A first deployment waits on the delivery listener until the operator delivers them.

[`ops/runbooks/key-recovery.md`](../ops/runbooks/key-recovery.md#secrets) gives the steps, and
`crates/node/src/secrets/mod.rs` documents the design.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).
