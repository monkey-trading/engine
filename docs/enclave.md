# The enclave guest

This page describes the boundary between the trading server's confidential virtual machine and the
host that runs it. It covers what the guest takes from the host, and how the guest keeps the host
from altering the rate of its clock.

[The image's README](../image/README.md) describes how the image is built, booted and released.
[The security model](security-model.md) states what each part of the system is trusted for.

## What the guest takes from the host

The engine takes input from the host through the following paths. Configuration keys call a running
trading server a node, as the first one below does.

- **The API port**, `node.listen`, which serves TLS with a key generated inside the enclave. It also
  answers the ACME authority's TLS-ALPN-01 validations, so the host forwards port 443 to it.
- **The handover port**, `tee.sealing.handover.listen`, where the next release asks for the
  enclave's keys. The request and the answer are attested, and the keys are encrypted, so the host
  only carries them.

  Each side takes the other's quote only from a CPU model that its configuration's
  `[[tee.cpu_models]]` lists, at that model's minimum firmware and microcode versions. A host
  therefore cannot offer a peer on a processor whose versions mean fewer fixes.
- **The delivery port**, `tee.sealing.secrets.listen`, where the operator delivers the server's
  secrets. The offer and the receipt are attested, and the bundle is encrypted and signed.
- **The metrics port**, `metrics.listen`, which serves `GET /metrics` over plain HTTP.
- **The outbound network**. This covers the venue feeds over TLS, the custody and checkpoint RPC
  endpoints over HTTPS, the ACME directory, alert webhooks, Roughtime servers, and DNS from the
  resolvers that DHCP names.

  The server also fetches its chip's certificates from AMD's key distribution service at
  `tee.kds_base`, so the deployment must allow outbound HTTPS to that address. The server relays
  those certificates only when the chip's certificate names the product line that `tee.processor`
  names.
- **The wall clock**, which the kernel sets once at boot from the emulated real-time clock. The
  engine takes its own time from signed Roughtime readings once the first arrives. It keeps the wall
  clock within a second of that time, as
  [where the engine's time comes from](#where-the-engines-time-comes-from) describes.
- **The data disk**, an ext4 filesystem on the first virtio disk, mounted at `/data` with `nosuid`,
  `nodev` and `noexec`. It holds `config.toml`, the history index, the recovery caches, the alert
  outbox, the custody cursor and the sealed keys.

  The log is on the second virtio disk, mounted at `/data/log` with the same options. The buffered
  writes of the first disk therefore never hold the log's syncs. A production build refuses a
  configuration whose log directory shares a device with the history index, the recovery caches or
  the daily snapshots.

  The root filesystem and `/dev` are read-only, so a path in the configuration outside `/data` fails
  at boot. The keys are sealed through `/dev/sev-guest` to this release's launch measurement and
  policy on this chip, so the host holds only ciphertext.

Two files on the data disk are the operator's one-off choices, and [init](../image/init) removes both
before the engine starts:

- `/data/new-key` seals new keys for a release that has none;
- `/data/predecessor` holds the `host:port` of the running release from which to take the keys.

A third file, `/data/frozen`, stays until the operator removes it. While it is there, the engine
starts with `--frozen` and admits no client request, as a log's last starts before a move to a new
vault need.

The kernel also reads input that the launch measurement does not cover, and nothing yet bounds what
a crafted input can do to it. That input is the following:

- the ext4 filesystem that the host builds;
- the ACPI tables that QEMU supplies;
- the emulated virtio devices, serial port and real-time clock;
- the DHCP replies.

Authenticating the data and log disks, and measuring the ACPI tables, are not yet done.

The guest runs no login or other service. [init](../image/init) mounts the filesystems and runs the
engine. When the engine exits, init syncs the disk and powers the guest off. The guest writes the
engine's logs to the serial console, and ignores an ACPI shutdown request, so every stop is a hard
stop.

The engine syncs each command to the disk before acknowledging it, so a hard stop loses nothing that
a client was told. A hard stop does not write the final checkpoint that a drained shutdown writes.
The commands after the last checkpoint therefore wait for the next server to sign one.

## The guest's clock

Every bound that the server keeps in monotonic time depends on that clock's rate. The bounds include
a price's age, the pace of sequenced time, the age of a trusted time sample and, through those,
`time.max_drift`. The image keeps the clock's rate out of the host's control in three ways:

- **Secure TSC.** Every vCPU launches with the SEV features `0x201`, which are SNPActive (bit 0) and
  SecureTSC (bit 9). The guest's timestamp counter then reads the processor's counter, scaled by
  values held in the guest's encrypted state. The host's own scaling and offset do not apply.

  The host chooses the frequency at launch, but cannot make the guest count at another frequency, or
  change it afterwards. The kernel stops the guest if the host intercepts a read of the counter or
  of its frequency.
- **The kernel times on the TSC.** With Secure TSC, the kernel treats the TSC as reliable. The
  measured command line includes `no-kvmclock`, which excludes a clock whose scale the host writes.

  The kernel's [configuration](../image/kernel.config) has no CPU frequency scaling and no ACPI
  processor driver. Nothing that the host supplies can therefore mark the TSC unstable once it is in
  use.
- **The server checks.** At boot, the host could still make the kernel distrust the TSC, for example
  by naming another hypervisor in its CPUID leaves. The kernel would then time on a clock that QEMU
  emulates. The host could also request a frequency too low for the hardware to count in.

  Before a server with real attestation opens its keys, it therefore reads the kernel's clocksource
  and the guest's TSC frequency. It refuses to start, raising the Critical alert
  `clocksource_unprotected`, unless the kernel times on the TSC at 1000 MHz or more.

The attestation report does not carry the SEV features, but the launch measurement covers each
vCPU's features. A launch without Secure TSC therefore measures to a different digest. A verifier
requires the release's `guest_features` to include both bits.

The `dev` variant launches with the same features. Under plain QEMU, which has no SEV-SNP, the guest
times on whatever clock QEMU provides, and the simulated enclave skips the server's check.

The documentation of `crates/node/src/tee/clock.rs` cites the processor manual, the SEV-SNP firmware
interface and the Linux sources for each of these steps. All three hold on an AMD EPYC 8224P host.

On that host, each guest's kernel reports `SEV: Status: SEV SEV-ES SEV-SNP SecureTSC`. The kernel
then switches to the `tsc` clocksource at 2549.890 MHz. The server's check passes, and the server
opens its keys. The server's refusal of an unprotected clock has not been seen on SEV-SNP hardware,
because every guest on that host launched with Secure TSC.

### Where the engine's time comes from

The guest runs no time service. Its kernel sets the wall clock once at boot from the emulated
real-time clock, which the host controls and which counts whole seconds. A guest therefore starts
seconds away from true time. The engine stamps nothing, and opens no venue connection, before its
first trusted time sample.

From then on, the engine reads its own clock. That clock is monotonic time, moved onto true time by
the signed Roughtime samples. The engine takes the samples in rounds no more than `time.interval`
apart. While a query is outstanding, the gap may reach `time.max_drift` and up to a second more.

Each round starts at its own fraction of a second, up to a second before it is due. A round may also
start within a second of a round that waited out a silent server. The rounds therefore spread evenly
across the second, however the host delays the replies.

The sequencer's stamps, the venue feeds' quote ages and leads, the time signed into each answer, the
screening decisions' expiries and the status read all use this clock.

- Each sample places true time within the second past the middle of the times on which its servers
  agree. On average, it places true time half a second past that middle. That is because the servers
  that the release configurations name sign whole seconds, rounded down.
- The first sample sets the clock.
- A later sample that puts true time more than `time.max_drift` from the clock does not move it. The
  sequencer halts on it with `clock_drift`, as it does for any clock beyond the bound.
- After more than 60 seconds without a sample, sequencing has halted, and the clock has run on its
  own projection. That projection can drift from true time by up to 1.25% of the time since the
  clock last took a sample.
- The 1.25% is made of three parts. Monotonic time's rate is taken to be within 0.5% of true time's.
  A fitted rate at which the clock may have run adds as much again. A slew adds 0.25%.
- The bound then widens by that much. The next sample sets the clock if it is within
  `time.max_drift` plus 1.25% of that time. After a gap shorter than the three hours across which
  the rate is fitted, the clock keeps the fitted rate.
- An honest outage of any length therefore recovers without a restart. A time that the servers moved
  further halts with `clock_drift`. When sequencing resumes, its pace starts from the clock, not
  from the stamps before the halt.
- Otherwise, the clock never steps. It runs at monotonic time's rate, corrected by the rate that a
  least-squares fit gives across the last three hours of samples, within 0.5%. The fit applies once
  the samples span five minutes.
- At each sample, the clock also slews, over a minute and at no more than 0.25%. It slews by how far
  it lies from the times within half a second of every time on which the recent samples agree.
- Consider every course of true time that passes through each sample's second, at a rate within
  0.5% of monotonic time's. The agreed times are where those courses put true time now.
- The agreed times are taken across the last 30 minutes of samples. They are taken from the newest
  sample back, until one leaves no such course. They therefore contain true time whenever the
  samples are honest, whatever their fractions of a second, their cadence or the fitted rate.
- The clock is therefore slewed to within half a second of true time, as a sample's estimate, half a
  second past its middle, is. Once the agreed times are narrower, it is slewed within them.
- A clock that slewed to each sample's estimate would chase the rounding by hundreds of
  milliseconds. Rounds started across the second narrow the agreed times instead.
- With honest servers, and replies as slow each way, the clock settles within 50 milliseconds of
  true time within an hour of its first sample. After a gap shorter than the three hours across
  which the rate is fitted, which keeps the fitted rate, it settles again within ten minutes. After
  a longer gap, which loses that rate, it settles within half an hour.
- The clock never runs backwards. It never runs more than 0.75% faster or slower than monotonic
  time, which is inside the 1% by which sequenced time gives way to it.

The host cannot forge a sample, but it can delay the replies. A delay widens a sample, and moves its
middle by up to half the delay. The host can therefore move the engine's clock only within the
samples' uncertainty.

While samples keep arriving, delays that grow or shrink steadily can steer both the fitted rate and
the slew. The host can therefore make the clock run up to 0.75% faster or slower than monotonic
time: 0.5% through the rate, and 0.25% through the slew.

`time.max_drift` and the 60-second grace keep their meaning against this clock. Monotonic time is
not disciplined, so the bounds that rest on its rate still rest on the hardware rather than the
network.

Inside the enclave, the engine also sets the guest's wall clock to its own whenever the two are more
than 100 milliseconds apart. It checks this at each sample, and every 10 seconds between them. It
raises the Warning `wall_clock_unset` while the kernel refuses.

Once the first sample has come, the readers that still read the wall clock therefore stay within
about 100 milliseconds of the engine's clock, however long the guest runs. Those readers are TLS
certificate checks, the log archive's upload signatures, attestation collateral dates, the custody
endpoint's block age, and alert timestamps.

A setting steps the wall clock, back as well as forward. The alert outbox therefore retries a page
dated past the wall clock for no more than its own lifetime, instead of refusing it. Setting the
wall clock moves neither monotonic time nor the engine's own clock.

A check that runs before the first sample reads the wall clock as the host set it. An example is a
successor's check of its predecessor's quote.

### The clock's rate on the EPYC 8224P host

On the AMD EPYC 8224P host, every guest's clock runs 0.2% fast. A benchmark guest counted 300.13
seconds of uptime in 299.51 seconds of the host's clock. Chrony holds the host's clock within 4
parts per million of true time.

The cause is the TSC frequency that the guest kernel takes:

- The host's TSC runs at its nominal 2550 MHz. The host kernel calibrates it at 2550.002 MHz.
- QEMU sets no `tsc-frequency`, and the firmware (SEV-SNP API 1.58) reports a GUEST_TSC_FREQ of 2555
  MHz.
- Linux 6.18 takes the guest's TSC frequency as GUEST_TSC_FREQ less the TSC_FACTOR in the SNP
  secrets page, which is 0.2% here. The kernel therefore reports
  `tsc: Detected 2549.890 MHz processor`.
- The guest's counter runs at about 2555.1 MHz, the host's TSC scaled up by 0.2%. The kernel
  therefore counts 0.2% more time than passes.

TSC_FACTOR corrects for a counter that runs below its nominal frequency, which this host's counter
does not. Nothing in the image causes the error. The kernel takes the frequency from the firmware,
and the measured command line cannot carry a frequency for each host. Whether a host BIOS setting,
such as spread-spectrum clocking, would make the counter run at the frequency that the kernel takes
is not known.

The clock discipline corrects the engine's time for the error, so a price's age, which sequenced
time measures, is unaffected. Monotonic time stays 0.2% fast on this host. Every bound kept in
monotonic time therefore runs out 0.2% sooner in true time. Such bounds include a venue connection's
`max_delay`, the pace of sequenced time, and the 60-second grace, which ends after about 59.88
seconds.
