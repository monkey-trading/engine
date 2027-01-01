//! This module holds the configuration of the release's prover, which a replay dispute side proves its games' last
//! steps with. The trading server sets it in `[replay_dispute.prover]`, and `engine watch` in `[dispute.prover]`.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Duration;

use alloy::primitives::B256;
use anyhow::ensure;
use serde::Deserialize;

use crate::config::SecretName;

/// The release's prover, by its backend. A side with no prover proves no step. A game that reaches its proof then ends
/// inconclusive, unless the other side proves it.
#[derive(Debug, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum ProverSection {
    /// Proves on the machine that the side runs on.
    Local(LocalProver),
    /// Proves on a cloud instance that the side starts for each proof and deletes once the proof is done. It is boxed,
    /// since it is far larger than the local backend.
    Cloud(Box<CloudProver>),
}

/// The local backend, which runs `engine-guest` with the releases' guest programs on the side's own machine.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalProver {
    /// The `engine-guest` host tool, which `scripts/build-guest-host.sh` builds.
    pub engine_guest: PathBuf,
    /// The guest programs' ELFs, which `scripts/build-guest.sh` builds, one for each release whose checkpoints the side
    /// may dispute. A game is proved with the guest whose program hash the game's release records. A checkpoint is
    /// judged by the release that was current when it was posted, so a guest stays in the list while a game over that
    /// release's checkpoints can play.
    pub guests: Vec<PathBuf>,
    /// A directory of the prover's own, for each proof's input, proof, parts and logs.
    pub work_dir: PathBuf,
    /// The most proofs that run at once. Each proof takes tens of GiB of memory and many cores, so the default is one.
    #[serde(default = "one")]
    pub at_once: NonZeroUsize,
}

/// The cloud backend, which starts an instance from the prover image in a Compute Engine project for each proof. The
/// instance reads the step's input from a Cloud Storage bucket, proves it, and writes the proof's parts back there. The
/// side deletes the instance and reads the parts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudProver {
    /// The project that the instances run in.
    pub project: String,
    /// The bucket that carries each step's input to its instance and the proof's parts back.
    pub bucket: String,
    /// The service account key that starts, reads and deletes the instances and reads and writes the bucket.
    pub credentials: CloudCredentials,
    /// The service account that the instances run as. It reads and writes the bucket, and pulls the prover image.
    pub instance_service_account: String,
    /// The prover image of each release whose checkpoints the side may dispute. A game is proved with the image whose
    /// program hash the game's release records.
    pub images: Vec<ProverImage>,
    /// Where an instance may start, in the order the side tries them. When the cloud rejects a placement, as when its
    /// zone has no capacity, the side tries the next.
    pub placements: Vec<Placement>,
    /// A directory of the side's own, for each proof's parts once they are read back.
    pub work_dir: PathBuf,
    /// The side's prefix. Each instance's name starts with it. Each instance's `engine-prover` label holds it. The
    /// side's objects in the bucket are under it. A side deletes every instance with its prefix that no live proof of
    /// its own run uses, so each side that shares a project needs a prefix of its own.
    pub name_prefix: String,
    /// The most instances that run at once. Proofs past the limit wait. The proof whose window closes first goes first.
    #[serde(default = "one")]
    pub at_once: NonZeroUsize,
    /// How long an instance may take to start the prover before the side deletes it and tries the next placement. The
    /// time covers the instance's boot, the GPU driver's installation and the prover image's download.
    #[serde(with = "humantime_serde", default = "default_boot_timeout")]
    pub boot_timeout: Duration,
    /// How long an instance may run before the cloud deletes it, whatever the side does. It limits the cost of an
    /// instance that a stopped side leaves running. It must be longer than the longest proof window plus the boot
    /// timeout, since the cloud cuts off a proof that runs longer.
    #[serde(with = "humantime_serde", default = "default_max_run")]
    pub max_run: Duration,
    /// The size of each instance's boot disk, which holds the prover image and the proof's files.
    #[serde(default = "default_disk_gb")]
    pub disk_gb: u64,
    /// The type of each instance's boot disk. The default is `pd-balanced`, which the G2 and C3 machine types accept.
    /// They do not accept `pd-standard`, which Compute Engine gives a disk of no type.
    #[serde(default = "default_disk_type")]
    pub disk_type: String,
    /// The image the instances boot. Its startup script runs the prover image with Docker.
    #[serde(default = "default_boot_image")]
    pub boot_image: String,
}

/// Where the cloud prover's service account key comes from.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CloudCredentials {
    /// A delivered secret that holds the key's JSON in base64. The trading server accepts its key only this way, since
    /// the host controls its files.
    Secret(SecretName),
    /// A file that holds the key's JSON. A watcher reads its key this way, since no bundle delivers a secret to it.
    File(PathBuf),
}

/// A release's prover image and the program hash of the guest it holds.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProverImage {
    /// The program hash that the release record stores for the release.
    pub program: B256,
    /// The image's reference, which a registry the instances can pull from serves, by its digest.
    pub image: String,
}

/// A zone and machine type that an instance may start in.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// The Compute Engine zone, such as `us-central1-a`.
    pub zone: String,
    /// The machine type, such as `g2-standard-48`.
    pub machine_type: String,
    /// Whether the instance has an NVIDIA GPU, on which the prover proves with SP1's GPU prover.
    #[serde(default)]
    pub gpu: bool,
    /// A GPU to attach, for a machine type that comes without one.
    #[serde(default)]
    pub accelerator: Option<Accelerator>,
    /// The instance's price per hour in US dollars, which each proof's log line multiplies by its time.
    pub hourly_usd: f64,
}

/// A GPU attached to an instance.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accelerator {
    /// The accelerator type, such as `nvidia-l4`.
    pub kind: String,
    /// How many of the accelerator to attach.
    pub count: u32,
}

impl ProverSection {
    /// Rejects a prover that can prove nothing.
    /// Error cases:
    /// - a local backend that names no guest
    /// - a cloud backend with any of these faults:
    ///   - an empty project, bucket, zone, machine type or disk type
    ///   - no image, or two images of one program
    ///   - no placement
    ///   - a placement that attaches a GPU but does not set `gpu = true`
    ///   - a price that is not a finite amount of zero or more
    ///   - a name prefix of more than 40 characters, or one that does not start with a lowercase letter, or one with
    ///     a character other than a lowercase letter, a digit or a hyphen
    ///   - a `max_run` no longer than the boot timeout, or longer than the 120 days that Compute Engine takes
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        match self {
            ProverSection::Local(local) => {
                ensure!(!local.guests.is_empty(), "the local prover's `guests` names no guest program");
            }
            ProverSection::Cloud(cloud) => cloud.check()?,
        }
        Ok(())
    }
}

impl CloudProver {
    /// Rejects a cloud prover that can prove nothing, as `ProverSection::check` describes.
    fn check(&self) -> anyhow::Result<()> {
        ensure!(!self.project.is_empty() && !self.bucket.is_empty(), "the cloud prover names no project or bucket");
        ensure!(!self.disk_type.is_empty(), "the cloud prover's `disk_type` is empty");
        ensure!(!self.images.is_empty(), "the cloud prover's `images` names no prover image");
        let programs: BTreeSet<_> = self.images.iter().map(|image| image.program).collect();
        ensure!(programs.len() == self.images.len(), "the cloud prover names two images of one program");
        ensure!(!self.placements.is_empty(), "the cloud prover's `placements` names no placement");
        for placement in &self.placements {
            ensure!(
                !placement.zone.is_empty() && !placement.machine_type.is_empty(),
                "a cloud prover placement names no zone or machine type"
            );
            ensure!(
                placement.accelerator.is_none() || placement.gpu,
                "the placement in {} attaches a GPU, so it must set `gpu = true`",
                placement.zone
            );
            ensure!(
                placement.hourly_usd.is_finite() && placement.hourly_usd >= 0.0,
                "the placement in {} has a price that is not zero or more",
                placement.zone
            );
        }
        let prefix = &self.name_prefix;
        ensure!(
            prefix.len() <= 40
                && prefix.starts_with(|c: char| c.is_ascii_lowercase())
                && prefix.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "the cloud prover's `name_prefix` must start with a lowercase letter and hold at most 40 lowercase \
             letters, digits and hyphens"
        );
        ensure!(
            self.max_run > self.boot_timeout && self.max_run <= Duration::from_secs(120 * 86_400),
            "the cloud prover's `max_run` must be longer than its boot timeout and at most 120 days"
        );
        Ok(())
    }
}

/// Returns one, the default number of proofs at once.
fn one() -> NonZeroUsize {
    NonZeroUsize::MIN
}

/// Returns ten minutes, the default time an instance may take to start the prover. An instance with a GPU often takes
/// several minutes to start and install its driver.
fn default_boot_timeout() -> Duration {
    Duration::from_secs(600)
}

/// Returns seven hours, the default time an instance may run. The launch's proof window is six hours, and the boot
/// timeout ten minutes.
fn default_max_run() -> Duration {
    Duration::from_secs(7 * 3_600)
}

/// Returns 100 GiB, the default boot disk. The prover image is a few GiB, and a proof's files are a few MiB.
fn default_disk_gb() -> u64 {
    100
}

/// Returns `pd-balanced`, the default boot disk type, which every machine type the runbook proposes accepts.
fn default_disk_type() -> String {
    "pd-balanced".to_owned()
}

/// Returns the family of Container-Optimized OS's stable images, which hold Docker and install NVIDIA's driver.
fn default_boot_image() -> String {
    "projects/cos-cloud/global/images/family/cos-stable".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The local backend reads its fields, with one proof at a time by default. An unknown backend or field is
    /// rejected, as is a limit of no proofs and a list of no guests.
    #[test]
    fn the_local_backend_reads_its_fields_and_rejects_unknown_ones() {
        let local = "backend = 'local'\nengine_guest = '/bin/engine-guest'\nguests = ['/a.elf', '/b.elf']\n\
                     work_dir = '/w'\n";
        let ProverSection::Local(read) = toml::from_str::<ProverSection>(local).unwrap() else { panic!("local") };
        assert_eq!(
            (read.engine_guest, read.guests.len(), read.at_once.get()),
            (PathBuf::from("/bin/engine-guest"), 2, 1)
        );
        assert!(toml::from_str::<ProverSection>(&format!("{local}at_once = 0\n")).is_err(), "no proofs at once");
        assert!(toml::from_str::<ProverSection>(&format!("{local}gpu = true\n")).is_err(), "an unknown field");
        let unknown = local.replace("'local'", "'remote'");
        assert!(toml::from_str::<ProverSection>(&unknown).is_err(), "an unknown backend");
        let none = toml::from_str::<ProverSection>(&local.replace("['/a.elf', '/b.elf']", "[]")).unwrap();
        assert!(none.check().unwrap_err().to_string().contains("no guest"));
    }

    /// A cloud backend with two placements, a GPU one first.
    const CLOUD: &str = "backend = 'cloud'\nproject = 'p'\nbucket = 'b'\ncredentials = { secret = 'gcp_prover' }\n\
        instance_service_account = 'prover@p.iam.gserviceaccount.com'\nwork_dir = '/w'\n\
        name_prefix = 'engine-prover'\n\
        [[images]]\nprogram = '0x9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a'\n\
        image = 'r/prover@sha256:aa'\n\
        [[placements]]\nzone = 'us-central1-a'\nmachine_type = 'g2-standard-48'\ngpu = true\nhourly_usd = 4.0\n\
        [[placements]]\nzone = 'us-central1-a'\nmachine_type = 'c3-standard-88'\nhourly_usd = 4.6\n";

    /// The cloud backend reads its fields with their defaults, and its credentials from a secret or a file. It needs a
    /// name prefix. It rejects what cannot prove: no image, two images of one program, a GPU attached to a placement
    /// that does not say it has one, a negative price, a name prefix that a Compute Engine name cannot start with, and
    /// a `max_run` no longer than the boot timeout.
    #[test]
    fn the_cloud_backend_reads_its_fields_and_rejects_what_cannot_prove() {
        let read = |text: &str| toml::from_str::<ProverSection>(text);
        let ProverSection::Cloud(cloud) = read(CLOUD).unwrap() else { panic!("cloud") };
        assert_eq!(cloud.credentials, CloudCredentials::Secret("gcp_prover".to_owned().try_into().unwrap()));
        assert_eq!((cloud.name_prefix.as_str(), cloud.at_once.get(), cloud.disk_gb), ("engine-prover", 1, 100));
        assert_eq!(cloud.disk_type, "pd-balanced");
        assert_eq!((cloud.boot_timeout, cloud.max_run), (Duration::from_secs(600), Duration::from_secs(7 * 3_600)));
        assert!((cloud.placements[0].gpu, cloud.placements[1].gpu) == (true, false));
        read(CLOUD).unwrap().check().unwrap();
        let file = CLOUD.replace("{ secret = 'gcp_prover' }", "{ file = '/etc/prover/key.json' }");
        let ProverSection::Cloud(cloud) = read(&file).unwrap() else { panic!("cloud") };
        assert_eq!(cloud.credentials, CloudCredentials::File("/etc/prover/key.json".into()));
        let rejected = |text: String, why: &str| {
            let err = read(&text).unwrap().check().unwrap_err();
            assert!(err.to_string().contains(why), "{why}: {err:#}");
        };
        let image = "[[images]]\nprogram = '0x9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a9a'\n\
                     image = 'r/other@sha256:bb'\n";
        rejected(format!("{CLOUD}{image}"), "two images of one program");
        let attached = "[[placements]]\nzone = 'us-east1-b'\nmachine_type = 'n1-standard-32'\nhourly_usd = 3.0\n\
                        accelerator = { kind = 'nvidia-tesla-t4', count = 4 }\n";
        rejected(format!("{CLOUD}{attached}"), "gpu = true");
        rejected(CLOUD.replace("hourly_usd = 4.6", "hourly_usd = -4.6"), "price");
        rejected(CLOUD.replace("name_prefix = 'engine-prover'", "name_prefix = 'Engine'"), "name_prefix");
        rejected(format!("max_run = '10m'\n{CLOUD}"), "max_run");
        assert!(read(&CLOUD.replace("name_prefix = 'engine-prover'\n", "")).is_err(), "no name prefix");
        let no_images = CLOUD.replace("[[images]]", "[[unused]]");
        assert!(read(&no_images).is_err(), "an unknown table");
    }
}
