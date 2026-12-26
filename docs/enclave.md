<!-- prose-check -->
# The enclave guest

This page describes the boundary between the trading server's confidential virtual machine and the
host that runs it. It covers what the guest takes from the host, and how the guest keeps the host
from altering the rate of the guest's clock.

- [What the guest takes from the host](#what-the-guest-takes-from-the-host)
- [The guest's clock](#the-guests-clock)

[The image's README](../image/README.md) describes how the image is built, booted and released.
[The security model](security-model.md) states what each part of the system is trusted for.

The guest runs under AMD SEV-SNP, which encrypts its memory. The host runs the guest, but cannot
read or change that memory. The guest is also called the enclave. QEMU is the program on the host
that emulates the guest's hardware. A vCPU is one of the guest's virtual processors. The page uses
the following terms:

- The **launch measurement** is a digest of the code and settings that the guest launched with.
- An **attestation report**, also called a quote, is a statement that the processor signs. The
  report carries the launch measurement, so a peer can check which release it is talking to.
- **Sealing** encrypts data under a key that the processor derives for one release on one chip.
- A **command** is an instruction that the trading server has accepted, such as an order.
- The **log** is the record of every command, in order.
- The **sequencer** is the part of the trading server that orders commands into the log. It gives
  each command a timestamp, and those timestamps are sequenced time.
- A **checkpoint** is the trading server's signed statement of its state at a point in the log.
- The **vault** is the contract on the blockchain that holds clients' deposits.

## What the guest takes from the host

The trading server takes input from the host through the paths that this section lists.
Configuration keys call a running trading server a node, as the first key below does.

### The ports

- **The API port**, `node.listen`, serves TLS with a key generated inside the enclave. The port also
  answers the ACME certificate authority's TLS-ALPN-01 validations. Those validations are how the
  authority confirms that the trading server controls its domain. The host therefore forwards port
  443 to the API port.
- **The handover port**, `tee.sealing.handover.listen`, is where a trading server running the next
  release asks for the enclave's keys. The request and the answer are attested. The keys travel
  encrypted, so the host only carries them.
- **The delivery port**, `tee.sealing.secrets.listen`, is where the operator delivers the trading
  server's secrets. When the operator connects, the trading server answers with an offer that
  carries a one-time key. The operator encrypts the secrets to that key. The offer and the trading
  server's receipt are both attested. The operator also signs the bundle of secrets.
- **The metrics port**, `metrics.listen`, serves `GET /metrics` over plain HTTP.

In a handover, the trading server running the current release passes its keys to a trading server
running the next release. Each of the two accepts the other's attestation report only from a CPU
model that its own configuration lists in `[[tee.cpu_models]]`. The firmware and microcode must also
be at or above that model's minimum versions. A host therefore cannot offer a peer on a processor
whose older versions lack fixes that the minimum versions carry.

### The outbound network

The trading server connects out to the following:

- the price feeds of the trading venues, over TLS;
- the custody and checkpoint RPC endpoints, through which the trading server reads the vault and
  posts checkpoints, over HTTPS;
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
takes its own time from signed Roughtime readings once the first trusted time sample arrives.
[The guest's clock](#the-guests-clock) defines a sample. Once the first sample has arrived, the
trading server keeps the wall clock within about 100 milliseconds of its own time, as
[The guest's wall clock](#the-guests-wall-clock) describes.

### The data and log disks

The data disk is an ext4 filesystem on the first virtio disk, a disk device that the host emulates.
The data disk is mounted at `/data` with `nosuid`, `nodev` and `noexec`. Those options stop a file
on the disk from being run directly as a program, or treated as a device. They also stop a file from
raising the privileges of a program that runs it. The data disk holds the following:

- `config.toml`;
- the history index, from which the trading server answers clients' account history;
- the recovery caches, copies of the state from which a restart resumes;
- the alert outbox, the alerts waiting to be sent;
- the custody cursor, which records how far the trading server has read the vault's deposits;
- the sealed keys.

The log is on the second virtio disk, mounted at `/data/log` with the same options. The buffered
writes to the first disk therefore never delay the log's flushes to disk. A production build rejects
a configuration whose log directory shares a device with the history index, the recovery caches or
the daily snapshots. The daily snapshots are copies of the state, taken at most once a day.

The root filesystem and `/dev` are read-only. A path in the configuration outside `/data` therefore
fails at boot.

The launch policy is the set of guest settings that the processor enforces. The trading server seals
its keys through `/dev/sev-guest` to this release's launch measurement and policy on this chip. The
host therefore holds only ciphertext.

### The files that choose how the trading server starts

Two files on the data disk are the operator's one-off choices. [init](../image/init), the guest's
first program, removes both before the trading server starts:

- When `/data/new-key` exists, init starts the trading server with `--new-key`. The trading server
  then seals new keys for a release that has none.
- When `/data/predecessor` exists, init passes its contents to the trading server with
  `--predecessor`. The file holds the `host:port` of the trading server that runs the current
  release. The new trading server takes its keys from that server.

A third file, `/data/frozen`, stays until the operator removes it. While the file exists, init
starts the trading server with `--frozen`, and the trading server accepts no client request.

The operator can move a trading server's state to a new log and a new vault. From the time the
operator freezes the old log until the move, `/data/frozen` must be present every time a trading
server on the old log starts. The file keeps any client request from changing the old log before the
new log carries the old log's state. It must also be present every time a trading server on the new
log starts, until that trading server opens to the public.

### Input that the launch measurement does not cover

The kernel reads input that the launch measurement does not cover. **Nothing yet limits what a
crafted input can do to the kernel.** That input is the following:

- the ext4 filesystem that the host builds;
- the ACPI tables that QEMU supplies, which describe the virtual hardware to the kernel;
- the emulated virtio devices, serial port and real-time clock;
- the DHCP replies.

The data and log disks are not yet authenticated. The ACPI tables are not yet measured.

### How the guest stops

The guest runs no login or other service. [init](../image/init) mounts the filesystems and runs the
trading server. When the trading server exits, init syncs the disk and powers the guest off.

The guest writes the trading server's diagnostic messages to the serial console. The guest ignores
an ACPI shutdown request, which is the host's request to shut down. Every stop is therefore a hard
stop.

The trading server syncs each command to disk before it acknowledges the command. A synced command
is durable. A hard stop therefore loses no command that a client was told about. A drained shutdown,
which finishes the work in hand first, writes a final checkpoint. A hard stop does not write that
checkpoint.

The commands after the last checkpoint are already on disk. They wait until a trading server that
runs after the stop signs a checkpoint that covers them.

## The guest's clock

Monotonic time is the kernel's clock of elapsed time, which only moves forward. The trading server
measures several limits in monotonic time, so every such limit depends on the rate of monotonic
time. The limits include the following:

- `feeds.venues.max_delay`, which limits a price's age;
- the pace of sequenced time;
- the age of a trusted time sample.

A venue connection's stream can fall behind its venue. The trading server measures the stream's
delay as the time since it sent the newest ping that the venue has answered in the stream.
`feeds.venues.max_delay` is the longest that delay may be. Past it, the connection's quotes count as
no quote.

The pace of sequenced time is a floor under the sequencer's timestamps. It keeps sequenced time
advancing at no less than 99% of monotonic time's rate, even when the clock that the sequencer reads
stalls or steps back.

A trusted time sample, or sample, is a set of signed readings of true time, taken from several
Roughtime servers in one round. The servers' readings agree on an interval of true times, the
sample's interval. That interval moves on with monotonic time after the sample is taken.

A sample also places true time within a single second of its interval, the sample's second.
[The rounds of samples](#the-rounds-of-samples) describes that second and the sample's estimate of
true time.

`time.max_drift` is the furthest that the trading server's clock, or a command's timestamp, may lie
from any time in the latest sample's interval. This limit depends on the rate of monotonic time too.
The reason is that the age of a sample, and the round-trip time of each query that produces it, are
measured in monotonic time.

The image keeps the rate of monotonic time out of the host's control in three ways:

1. Secure TSC fixes the rate of the guest's timestamp counter, the TSC.
2. The kernel keeps time with the TSC.
3. The trading server checks the kernel's clock before it obtains its keys.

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
values that the guest reads. The kernel would then keep time with a clock that QEMU emulates.

The processor reports the guest's TSC frequency to the kernel in whole megahertz. The host could
also request a frequency so low that the rounded report differs from the true frequency by more than
0.1%. The host could even request a frequency that the processor reports as zero. At zero, the
kernel would calibrate the TSC against clocks that the host emulates.

A trading server that takes its attestation reports from the processor therefore reads the kernel's
clocksource and the guest's TSC frequency before it obtains its keys. The clocksource is the counter
that the kernel keeps time with. The check comes first whether the trading server unseals its keys,
creates them or takes them from a trading server running the current release.

The trading server starts only if the kernel keeps time with the TSC at 1000 MHz or more. Otherwise,
it raises the Critical alert `clocksource_unprotected` and does not start.

The attestation report does not carry the SEV features, but the launch measurement covers each
vCPU's features. A launch without Secure TSC therefore produces a different launch measurement. Each
release has a manifest, the file that a verifier checks the release's attestation reports against.
The manifest records, as `guest_features`, the SEV features that the release's vCPUs launch with. A
verifier requires that value to include SNPActive and SecureTSC.

The `dev` variant of the image launches with the same features. Under plain QEMU, which has no
SEV-SNP, the guest keeps time with whatever clock QEMU provides. The trading server then uses
simulated attestation, and skips the check.

The documentation of `crates/node/src/tee/clock.rs` cites the processor manual, the SEV-SNP firmware
interface and the Linux sources for each of these steps. All three protections hold on an AMD EPYC
8224P host.

On that host, each guest's kernel reports `SEV: Status: SEV SEV-ES SEV-SNP SecureTSC`. The kernel
then switches to the `tsc` clocksource at 2549.890 MHz. The trading server's check passes, and the
trading server starts. The check's rejection of an unprotected clock has not been seen on SEV-SNP
hardware, because every guest on that host launched with Secure TSC.

### Where the engine's time comes from

The guest runs no time service. Its kernel sets the wall clock once at boot from the emulated
real-time clock. The host controls the emulated real-time clock, which counts whole seconds. A guest
therefore starts seconds away from true time.

The trading server timestamps no command, and opens no venue connection, before its first sample.
From the first sample on, the trading server reads its own clock. That clock starts at the first
sample's estimate, and advances with monotonic time. Later samples correct it, as the rest of this
section describes.

The following parts of the trading server use its own clock:

- the sequencer's timestamps;
- the venue feeds' checks of how old a price quote is, and of how far ahead of the clock its date
  is;
- the time signed into each API answer;
- the expiry of each screening decision, a signed decision from the screening service on whether an
  account may trade;
- the status endpoint.

#### The rounds of samples

The trading server takes the samples in rounds. While no query is outstanding, rounds start no more
than `time.interval` apart. While a query is outstanding, the gap between rounds can grow to
`time.max_drift` plus up to a second.

Each round starts at its own fraction of a second past a whole second, and that fraction differs
from round to round. A round starts at its fraction, up to a second before the round is due. When a
round waits for a silent server, the next round starts within a second of the end of the earlier
round. The next round still starts at its own fraction. The rounds' starts therefore spread evenly
across the fractions of a second, however the host delays the replies.

The servers that the release configurations name sign whole seconds, rounded down. The times on
which a sample's servers agree form the sample's interval. Each sample's second is therefore the
second that follows the middle of that interval. On average, true time is half a second past the
interval's middle. A sample's estimate of true time is therefore the middle of the sample's second.

A round makes a sample only when its servers' readings agree on an interval at least one second
narrower than `time.max_drift`. A clock within a second of true time is then within
`time.max_drift` of every time in the interval. Replies slow enough to make the interval wider than
that make no sample. A host can delay replies by that much. The trading server is then left without a
sample, as when replies are dropped, and the sequencer halts 60 seconds after the last sample.

#### How samples correct the clock

A clock can be corrected in two ways. Stepping a clock jumps it to a new time. Slewing a clock runs
it slightly fast or slow until it shows the right time. The trading server's clock follows these
rules:

- The first sample sets the clock.
- A later sample whose interval holds any time more than `time.max_drift` from the clock does not
  move the clock. The sequencer halts on that sample with the Critical alert `clock_drift`. The
  sequencer also halts whenever the clock, or a command's timestamp, is more than `time.max_drift`
  from any time in the latest sample's interval.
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

A possible course of true time is a course that advances at a rate within 0.5% of monotonic time's
rate, and that passes through every recent sample's second. The agreed times are where the possible
courses put true time now. The trading server takes the samples of the last 30 minutes, newest
first. It leaves out the first sample that would leave no possible course, and every older sample.

The agreed times therefore contain true time whenever the samples are honest. That holds whatever
the fractions of a second at which the samples are taken, their cadence or the fitted rate.

The clock slews towards the nearest time that lies within the agreed times, and within half a second
of every agreed time. While the agreed times span more than half a second, only a central part of
them meets both conditions. Once they span half a second or less, every time within them meets both
conditions. The clock is therefore slewed to within half a second of true time. A single sample's
estimate is also within half a second of true time.

A clock that slewed to each sample's estimate would chase the servers' rounding by hundreds of
milliseconds. Instead, rounds that start across the second narrow the agreed times.

Assume that the servers are honest, and that replies take as long in each direction. The clock then
settles within 50 milliseconds of true time within an hour of its first sample. After an outage
shorter than three hours, the clock settles again within ten minutes. After a longer outage, it
settles within half an hour.

Between the samples that set the clock, the clock never runs backwards. Between those samples, it
also never runs more than 0.75% faster or slower than monotonic time. That is inside the 1% by which
sequenced time may fall behind monotonic time. Sequenced time can therefore always follow the clock.

#### After an outage

After more than 60 seconds without a sample, sequencing has halted. The 60 seconds are the grace
that the trading server allows without a sample. Until the next sample arrives, the clock runs on
its projection, the time that the clock's last fitted rate and slew predict.

That projection can drift from true time by up to 1.25% of the time since the clock last took a
sample. The 1.25% has three parts:

- 0.5% for monotonic time's rate, which the clock takes to be within 0.5% of true time's rate;
- 0.5% for a fitted rate at which the clock may have run;
- 0.25% for a slew.

The limit for the next sample therefore widens. The combined limit is `time.max_drift` plus 1.25% of
the time since the clock last took a sample. The next sample sets the clock if the clock is within
the combined limit of every time in the sample's interval. Setting the clock in this way can move it
backwards.

After an outage shorter than three hours, the clock keeps its fitted rate. The rate is fitted across
the samples of the last three hours. After a longer outage, those samples hold none from before the
outage, so the clock loses the fitted rate.

When the servers are honest, the clock therefore recovers from an outage of any length without a
restart. A sample whose interval holds any time beyond the combined limit from the clock does not
set the clock. Sequencing remains halted, and the trading server raises the Critical alert
`clock_drift`. When sequencing resumes, the pace of sequenced time starts from the clock, not from
the timestamps before the halt.

#### What the host can do to the clock

The host cannot forge a sample, but it can delay the replies. A delay widens a sample, and moves the
sample's middle by up to half the delay. The host can therefore move the trading server's clock only
within the samples' uncertainty.

A host can first move the clock this way, then delay replies the other way. A later sample can then
place true time more than `time.max_drift` from the clock. Sequencing halts with `clock_drift`,
although the host has not changed the clock itself. The host gains nothing it could not get by
dropping replies, which halts sequencing too.

While samples keep arriving, delays that grow or shrink steadily can steer both the fitted rate and
the slew. The host can therefore make the clock run up to 0.75% faster or slower than monotonic
time. Up to 0.5% comes from steering the fitted rate, and up to 0.25% from steering the slew.

`time.max_drift` still limits how far a sample may place true time from this clock. The 60-second
grace is still measured in monotonic time, which the samples do not correct. The limits that rest on
the rate of monotonic time therefore still rest on the hardware, not on the network.

#### The guest's wall clock

Inside the enclave, the trading server also sets the guest's wall clock to its own clock whenever
the two are more than 100 milliseconds apart. The trading server compares the two clocks at each
sample, and every 10 seconds between samples. While the kernel fails to set the wall clock, the
trading server raises the Warning `wall_clock_unset`.

The following parts of the trading server still read the wall clock:

- TLS certificate checks;
- the request signatures on uploads of the log to its storage bucket, which carry the current time;
- the dates checked on attestation collateral, the certificates and revocation lists against which
  an attestation report is checked;
- the custody endpoint's block age;
- alert timestamps.

Once the first sample has arrived, the wall-clock time that these parts read stays within about 100
milliseconds of the trading server's clock. The limit of about 100 milliseconds holds however long
the guest runs.

Each setting of the wall clock steps it, backwards as well as forwards. The alert outbox therefore
retries an alert notification dated after the wall clock's time, instead of rejecting it. The outbox
retries such a notification for no longer than the notification's own lifetime. Setting the wall
clock moves neither monotonic time nor the trading server's own clock.

A check that runs before the first sample reads the wall clock as the host set it. One such check is
made during a handover. The trading server running the new release then checks the attestation
report of the trading server it takes over from.

### The clock's rate on the EPYC 8224P host

On the AMD EPYC 8224P host, the kernel of every guest counts time 0.2% fast. A benchmark guest
counted 300.13 seconds of uptime in 299.51 seconds of the host's clock. The host's time daemon,
chrony, holds the host's clock within 4 parts per million of true time.

The cause is the TSC frequency that the guest kernel assumes:

- The host's TSC runs at its nominal 2550 MHz. The host kernel calibrates it at 2550.002 MHz.
- QEMU sets no `tsc-frequency`, and the firmware (SEV-SNP API 1.58) reports a guest TSC frequency of
  2555 MHz in the register GUEST_TSC_FREQ.
- Linux 6.18 assumes that the guest's TSC runs at the frequency in GUEST_TSC_FREQ, reduced by the
  percentage TSC_FACTOR. TSC_FACTOR is held in the SNP secrets page, a page of values that the
  firmware gives the guest.
- TSC_FACTOR is 0.2% here. The kernel therefore reports `tsc: Detected 2549.890 MHz processor`.
- The guest's counter runs at about 2555.1 MHz, the host's TSC scaled up by 0.2%. The kernel
  therefore counts 0.2% more time than passes.

TSC_FACTOR corrects for a counter that runs below its nominal frequency. This host's counter does
not run below its nominal frequency. Nothing in the image causes the error. The kernel takes the
frequency from the firmware, and the measured command line cannot carry a frequency for each host.

It is not known whether a host BIOS setting, such as spread-spectrum clocking, would make the
counter run at the frequency that the kernel assumes.

The trading server's corrections remove the error from its own clock. A price's age, which sequenced
time measures, is therefore unaffected. So is each market's maximum price age, which is also counted
in sequenced time. Monotonic time stays 0.2% fast on this host, so every limit kept in monotonic
time runs out 0.2% sooner in true time. Such limits include `feeds.venues.max_delay`, the pace of
sequenced time, and the 60-second grace. The grace ends after about 59.88 seconds.
