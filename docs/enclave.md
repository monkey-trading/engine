<!-- prose-check -->
# The enclave guest

This page describes the boundary between the trading server's confidential virtual machine and the
host that runs it. It covers what the guest takes from the host, and how the guest keeps the host
from altering the rate of its clock.

[The image's README](../image/README.md) describes how the image is built, booted and released.
[The security model](security-model.md) states what each part of the system is trusted for.

The guest runs under AMD SEV-SNP, which encrypts its memory. The host runs the guest, but cannot
read or change that memory. This page calls the guest the enclave. The page uses the following
terms:

- The **launch measurement** is a digest of the code and settings that the guest launched with.
- An **attestation report**, also called a quote, is a statement that the processor signs. The
  report carries the launch measurement, so a peer can check which release it is talking to.
- **Sealing** encrypts data under a key that the processor derives for one release on one chip.

## What the guest takes from the host

The trading server takes input from the host through the paths that this section lists.
Configuration keys call a running trading server a node, as the first key below does.

### The ports

- **The API port**, `node.listen`, serves TLS with a key generated inside the enclave. The port also
  answers the ACME certificate authority's TLS-ALPN-01 validations. Those validations are how the
  authority confirms that the trading server holds its domain. The host therefore forwards port 443
  to the API port.
- **The handover port**, `tee.sealing.handover.listen`, is where the next release asks for the
  enclave's keys. The request and the answer are attested. The keys travel encrypted, so the host
  only carries them.
- **The delivery port**, `tee.sealing.secrets.listen`, is where the operator delivers the trading
  server's secrets. The trading server's offer, which names a one-time key to encrypt the secrets
  to, is attested, and so is its receipt. The operator encrypts and signs the bundle of secrets.
- **The metrics port**, `metrics.listen`, serves `GET /metrics` over plain HTTP.

In a handover, each side accepts the other's attestation report only from a CPU model that its
configuration's `[[tee.cpu_models]]` lists. The firmware and microcode must also be at or above that
model's minimum versions. A host therefore cannot offer a peer on a processor whose older versions
lack fixes that the minimum versions carry.

### The outbound network

The trading server connects out to the following:

- the price feeds of the trading venues, over TLS;
- the custody and checkpoint RPC endpoints, which give access to the blockchain, over HTTPS;
- the ACME certificate authority's directory;
- the alert webhooks;
- the Roughtime servers, which sign the current time;
- the DNS resolvers that DHCP names.

The trading server also fetches its chip's certificates from AMD's key distribution service at
`tee.kds_base`. The deployment must therefore allow outbound HTTPS to that address. The trading
server serves those certificates at `GET /v1/attestation/collateral`. It serves them only when the
chip's certificate names the product line that `tee.processor` names.

### The wall clock

The kernel sets the wall clock once at boot from the emulated real-time clock. The trading server
takes its own time from signed Roughtime readings once the first reading arrives. After that, the
trading server keeps the wall clock within about 100 milliseconds of its own time.
[Where the engine's time comes from](#where-the-engines-time-comes-from) describes how.

### The data and log disks

The data disk is an ext4 filesystem on the first virtio disk, a disk device that the host emulates.
The data disk is mounted at `/data` with `nosuid`, `nodev` and `noexec`. The data disk holds the
following:

- `config.toml`;
- the history index;
- the recovery caches;
- the alert outbox;
- the custody cursor, which records how far the trading server has read the vault's deposits;
- the sealed keys.

The log is on the second virtio disk, mounted at `/data/log` with the same options. The buffered
writes to the first disk therefore never delay the log's flushes to disk. A production build rejects
a configuration whose log directory shares a device with the history index, the recovery caches or
the daily snapshots.

The root filesystem and `/dev` are read-only. A path in the configuration outside `/data` therefore
fails at boot. The trading server seals its keys through `/dev/sev-guest` to this release's launch
measurement and policy on this chip. The launch policy is the set of guest settings that the
processor enforces. The host therefore holds only ciphertext.

### The files that choose how the trading server starts

Two files on the data disk are the operator's one-off choices. [init](../image/init), the guest's
first program, removes both before the trading server starts:

- When `/data/new-key` exists, init starts the trading server with `--new-key`. The trading server
  then seals new keys for a release that has none.
- `/data/predecessor` holds the `host:port` of the running release from which to take the keys.

A third file, `/data/frozen`, stays until the operator removes it. While the file exists, init
starts the trading server with `--frozen`, and the trading server admits no client request. A log's
last starts before a move to a new vault run this way. The new log's starts before its public
opening run this way too.

### Input that the launch measurement does not cover

**Warning: the kernel reads input that the launch measurement does not cover, and nothing yet limits
what a crafted input can do to the kernel.** That input is the following:

- the ext4 filesystem that the host builds;
- the ACPI tables that QEMU supplies, which describe the virtual hardware to the kernel;
- the emulated virtio devices, serial port and real-time clock;
- the DHCP replies.

The data and log disks are not yet authenticated. The ACPI tables are not yet measured.

### How the guest stops

The guest runs no login or other service. [init](../image/init) mounts the filesystems and runs the
trading server. When the trading server exits, init syncs the disk and powers the guest off.

The guest writes the trading server's logs to the serial console. The guest ignores an ACPI shutdown
request, which is the host's request to shut down. Every stop is therefore a hard stop.

The trading server writes each command to disk before it acknowledges the command. A hard stop
therefore loses no command that a client was told about. A checkpoint is the trading server's
signed statement of the state at a point in the log. A drained shutdown, which finishes the work in
hand first, writes a final checkpoint. A hard stop does not write that checkpoint.

The commands after the last checkpoint are already on disk. They wait until a trading server that
runs after the stop signs a checkpoint that covers them.

## The guest's clock

Monotonic time is the kernel's count of elapsed time, which only moves forward. The trading server
keeps several limits in monotonic time, so every such limit depends on that clock's rate. The limits
include the following:

- the limits on a price's age;
- the pace of sequenced time, the time that the sequencer gives each command it orders into the log;
- the age of a trusted time sample;
- through those, `time.max_drift`, the furthest that a sample may place true time from the trading
  server's clock.

The image keeps the clock's rate out of the host's control in three ways:

1. Secure TSC fixes the rate of the guest's timestamp counter, the TSC.
2. The kernel keeps time with the TSC.
3. The trading server checks the kernel's clock before it opens its keys.

**Secure TSC.** Every vCPU launches with the SEV features `0x201`, which are SNPActive (bit 0) and
SecureTSC (bit 9). The guest's TSC then reads the processor's counter, scaled by values held in the
guest's encrypted state. The host's own scaling and offset do not apply.

The host chooses the TSC's frequency at launch. The host cannot make the guest count at another
frequency, or change the frequency afterwards. The kernel stops the guest if the host intercepts a
read of the counter or of its frequency.

**The kernel keeps time with the TSC.** With Secure TSC, the kernel treats the TSC as reliable. The
measured command line includes `no-kvmclock`, which excludes a clock whose scale the host writes.

The kernel's [configuration](../image/kernel.config) has no CPU frequency scaling and no ACPI
processor driver. Nothing that the host supplies can therefore mark the TSC unstable once the
kernel uses it.

**The trading server's check.** At boot, the host could still make the kernel distrust the TSC. For
example, the host could name another hypervisor in the CPUID leaves, the processor identification
values that the guest reads. The kernel would then keep time with a clock that QEMU emulates. The
host could also request a frequency too low for the hardware to count in.

A trading server with real attestation therefore reads the kernel's clocksource and the guest's TSC
frequency before it opens its keys. The clocksource is the counter that the kernel keeps time with.
The trading server starts only if the kernel keeps time with the TSC at 1000 MHz or more. Otherwise,
it raises the Critical alert `clocksource_unprotected` and does not start.

The attestation report does not carry the SEV features, but the launch measurement covers each
vCPU's features. A launch without Secure TSC therefore measures to a different digest. A verifier
requires the release's `guest_features` to include both bits.

The `dev` variant of the image launches with the same features. Under plain QEMU, which has no
SEV-SNP, the guest keeps time with whatever clock QEMU provides. The simulated enclave then skips
the trading server's check.

The documentation of `crates/node/src/tee/clock.rs` cites the processor manual, the SEV-SNP firmware
interface and the Linux sources for each of these steps. All three protections hold on an AMD EPYC
8224P host.

On that host, each guest's kernel reports `SEV: Status: SEV SEV-ES SEV-SNP SecureTSC`. The kernel
then switches to the `tsc` clocksource at 2549.890 MHz. The trading server's check passes, and the
trading server opens its keys. The check's rejection of an unprotected clock has not been seen on
SEV-SNP hardware, because every guest on that host launched with Secure TSC.

### Where the engine's time comes from

The guest runs no time service. Its kernel sets the wall clock once at boot from the emulated
real-time clock. The host controls that clock, which counts whole seconds. A guest therefore starts
seconds away from true time.

The trading server timestamps no command, and opens no venue connection, before its first trusted
time sample. A sample is a set of signed readings of true time, taken from several Roughtime servers
in one round. From the first sample on, the trading server reads its own clock. That clock is
monotonic time, moved onto true time by the samples.

The following parts of the trading server use its own clock:

- the sequencer's timestamps;
- the venue feeds' checks of how old a price quote is, and of how far ahead of the clock its date
  is;
- the time signed into each API answer;
- the expiry of each screening decision, the access source's signed verdict on an account;
- the status endpoint.

#### The rounds of samples

The trading server takes the samples in rounds. Rounds start no more than `time.interval` apart.
While a query is outstanding, the gap between rounds is at most `time.max_drift` plus one second.

Each round has its own point within the second, which differs from round to round. A round starts at
that point, up to a second before the round is due. A round that follows one that waited for a
silent server starts within a second of that round's end, still at its own point. The rounds
therefore spread evenly across the second, however the host delays the replies.

The servers that the release configurations name sign whole seconds, rounded down. Each sample
therefore places true time within the second past the middle of the times on which its servers
agree. On average, true time is half a second past that middle.

#### How samples correct the clock

A clock can be corrected in two ways. Stepping a clock jumps it to a new time. Slewing a clock runs
it slightly fast or slow until it shows the right time. The trading server's clock follows these
rules:

- The first sample sets the clock.
- A later sample that puts true time more than `time.max_drift` from the clock does not move the
  clock. The sequencer halts on that sample with the Critical alert `clock_drift`. The sequencer
  halts in the same way for any clock beyond that limit.
- An outage is a gap of more than 60 seconds since the last sample. The sample that ends an outage
  can set the clock afresh, within a wider limit. [After an outage](#after-an-outage) describes this
  case.
- In every other case, the clock never steps. [While samples arrive](#while-samples-arrive)
  describes this case.

#### While samples arrive

While samples arrive no more than 60 seconds apart, the clock runs at monotonic time's rate,
corrected by a fitted rate. The fitted rate comes from a least-squares fit across the last three
hours of samples. The fit applies once the samples span five minutes. The fitted rate differs from
monotonic time's rate by at most 0.5%.

At each sample, the clock also slews over a minute, at no more than 0.25%. The slew's target comes
from the agreed times, the current times that the recent samples all allow, as follows.

A possible course of true time passes through every recent sample's second, at a rate within 0.5% of
monotonic time's. The agreed times are where the possible courses put true time now. The trading
server takes the samples of the last 30 minutes, newest first. It leaves out the first sample that
would leave no possible course, and every older sample.

The agreed times therefore contain true time whenever the samples are honest. That holds whatever
the samples' points within the second, their cadence or the fitted rate.

The clock slews towards the nearest time that lies within half a second of every agreed time. The
clock is therefore slewed to within half a second of true time. A sample's own estimate, half a
second past its middle, is also within half a second of true time. Once the agreed times span half a
second or less, the clock is slewed into them.

A clock that slewed to each sample's estimate would chase the servers' rounding by hundreds of
milliseconds. Instead, rounds that start across the second narrow the agreed times.

Assume that the servers are honest, and that replies take as long in each direction. The clock then
settles within 50 milliseconds of true time within an hour of its first sample. After an outage
shorter than three hours, the clock keeps its fitted rate and settles again within ten minutes.
After a longer outage, the clock loses that rate and settles within half an hour.

Between the samples that set the clock, the clock never runs backwards. Between those samples, it
also never runs more than 0.75% faster or slower than monotonic time. That is inside the 1% by which
sequenced time may fall behind the pace of monotonic time.

#### After an outage

After more than 60 seconds without a sample, sequencing has halted. The 60 seconds are the grace
that the trading server allows without a sample. Until the next sample, the clock has run on its
projection, the time that its last rate and slew give.

That projection can drift from true time by up to 1.25% of the time since the clock last took a
sample. The 1.25% has three parts:

- 0.5% for monotonic time's rate, which the clock takes to be within 0.5% of true time's rate;
- 0.5% for a fitted rate at which the clock may have run;
- 0.25% for a slew.

The limit for the next sample therefore widens by 1.25% of the time since the last sample. The next
sample sets the clock if it is within `time.max_drift` plus that widening. Setting the clock in this
way can move it backwards.

After an outage shorter than three hours, the clock keeps its fitted rate. The rate is fitted across
three hours of samples, so a longer outage loses it.

An honest outage of any length therefore ends without a restart. A sample whose time the servers
moved further than the widened limit halts sequencing with `clock_drift`. When sequencing resumes,
the pace of sequenced time starts from the clock, not from the timestamps before the halt.

#### What the host can do to the clock

The host cannot forge a sample, but it can delay the replies. A delay widens a sample, and moves the
sample's middle by up to half the delay. The host can therefore move the trading server's clock only
within the samples' uncertainty.

While samples keep arriving, delays that grow or shrink steadily can steer both the fitted rate and
the slew. The host can therefore make the clock run up to 0.75% faster or slower than monotonic
time. Up to 0.5% comes from steering the fitted rate, and up to 0.25% from steering the slew.

`time.max_drift` and the 60-second grace keep their meaning against this clock. Monotonic time is
not corrected by the samples. The limits that rest on its rate therefore still rest on the hardware,
not on the network.

#### The guest's wall clock

Inside the enclave, the trading server also sets the guest's wall clock to its own clock whenever
the two are more than 100 milliseconds apart. The trading server compares the two clocks at each
sample, and every 10 seconds between samples. While the kernel fails to set the wall clock, the
trading server raises the Warning `wall_clock_unset`.

Once the first sample has arrived, the following stay within about 100 milliseconds of the trading
server's clock, however long the guest runs:

- TLS certificate checks;
- the signatures on the log archive's uploads;
- the dates checked on attestation collateral;
- the custody endpoint's block age;
- alert timestamps.

These are the parts that still read the wall clock.

Each setting of the wall clock steps it, backwards as well as forwards. The alert outbox therefore
retries an alert notification dated after the wall clock's time, instead of rejecting it. The outbox
retries such a notification for no longer than the notification's own lifetime. Setting the wall
clock moves neither monotonic time nor the trading server's own clock.

A check that runs before the first sample reads the wall clock as the host set it. An example is the
check that a new release makes of the running release's attestation report during a handover.

### The clock's rate on the EPYC 8224P host

On the AMD EPYC 8224P host, the kernel of every guest counts time 0.2% fast. A benchmark guest
counted 300.13 seconds of uptime in 299.51 seconds of the host's clock. The host's time daemon,
chrony, holds the host's clock within 4 parts per million of true time.

The cause is the TSC frequency that the guest kernel assumes:

- The host's TSC runs at its nominal 2550 MHz. The host kernel calibrates it at 2550.002 MHz.
- QEMU sets no `tsc-frequency`, and the firmware (SEV-SNP API 1.58) reports a GUEST_TSC_FREQ of 2555
  MHz.
- Linux 6.18 takes the guest's TSC frequency as GUEST_TSC_FREQ less TSC_FACTOR. TSC_FACTOR is a
  correction in the SNP secrets page, a page of values that the firmware gives the guest.
- TSC_FACTOR is 0.2% here. The kernel therefore reports `tsc: Detected 2549.890 MHz processor`.
- The guest's counter runs at about 2555.1 MHz, the host's TSC scaled up by 0.2%. The kernel
  therefore counts 0.2% more time than passes.

TSC_FACTOR corrects for a counter that runs below its nominal frequency. This host's counter does
not run below its nominal frequency. Nothing in the image causes the error. The kernel takes the
frequency from the firmware, and the measured command line cannot carry a frequency for each host.

It is not known whether a host BIOS setting, such as spread-spectrum clocking, would make the
counter run at the frequency that the kernel assumes.

The trading server's corrections remove the error from its own clock. A price's age, which
sequenced time measures, is therefore unaffected. Monotonic time stays 0.2% fast on this host, so
every limit kept in monotonic time runs out 0.2% sooner in true time. Such limits include a venue
connection's `max_delay`, the pace of sequenced time, and the 60-second grace. The grace ends after
about 59.88 seconds.
