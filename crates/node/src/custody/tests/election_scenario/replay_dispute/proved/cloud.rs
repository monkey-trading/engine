//! This module is the proved scenario's cloud variant, which `scripts/dev-cloud-prover.sh` runs. The watcher proves on
//! the cloud backend over the loopback stand-in for the cloud's APIs. Each instance that the stand-in starts runs the
//! startup script, which runs the prover image as a local Docker container. The stand-in rejects the GPU machine type
//! once for each of the scenario's two proofs, since its instances have no GPU, so each proof falls back to the CPU
//! one. Each backend takes its name as its prefix, so the second proof finds none of the first's objects and proves
//! again.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use alloy::primitives::{B256, keccak256};

use crate::dispute::prove::Prover;
use crate::dispute::prove::cloud::stand_in::{Runner, StandIn};
use crate::dispute::prove::cloud::{Cloud, Endpoints};

/// The GPU machine type, which the stand-in rejects once for each proof, and the CPU one.
const GPU: &str = "g2-standard-48";
const CPU: &str = "c3-standard-88";
/// The bucket that the scenario's proofs use.
const BUCKET: &str = "proofs";
/// The name of the first proof's backend, and so its prefix, under which the scenario reads the proof's input and log.
const FIRST: &str = "first";

/// The stand-in, and what each backend over it shares.
pub(super) struct Cloudy {
    stand_in: StandIn,
    work: PathBuf,
    program: B256,
    image: String,
}

impl Cloudy {
    /// Starts a stand-in whose instances run the prover image `image`, which holds the guest of `program`, and whose
    /// files are under `work`.
    pub(super) async fn start(work: &Path, program: B256, image: String) -> Self {
        let runner = Runner::Script { docker: PathBuf::from("docker"), work: work.join("instances") };
        let stand_in = StandIn::start(runner).await;
        stand_in.reject(GPU, 2);
        std::fs::create_dir_all(work).expect("the scenario's directory");
        std::fs::write(work.join("key.json"), stand_in.key_json.as_slice()).expect("the service account key");
        Self { stand_in, work: work.to_owned(), program, image }
    }

    /// Returns a backend over the stand-in whose prefix is `name`, its parts read back into the directory `name`.
    pub(super) fn backend(&self, name: &str) -> Cloud {
        let section = format!(
            "backend = 'cloud'\nproject = 'p'\nbucket = '{BUCKET}'\ncredentials = {{ file = '{key}' }}\n\
             instance_service_account = 'instance@p.iam.gserviceaccount.com'\nwork_dir = '{work}'\n\
             boot_timeout = '60s'\nname_prefix = '{name}'\n[[images]]\nprogram = '{program}'\nimage = '{image}'\n\
             [[placements]]\nzone = 'zone-a'\nmachine_type = '{GPU}'\ngpu = true\nhourly_usd = 4.0\n\
             [[placements]]\nzone = 'zone-a'\nmachine_type = '{CPU}'\nhourly_usd = 4.6\n",
            key = self.work.join("key.json").display(),
            work = self.work.join(name).display(),
            program = self.program,
            image = self.image,
        );
        let crate::config::ProverSection::Cloud(section) = toml::from_str(&section).expect("the cloud prover's config")
        else {
            panic!("a cloud prover")
        };
        let endpoints = Endpoints { compute: self.stand_in.url.clone(), storage: self.stand_in.url.clone() };
        Cloud::new(&section, endpoints, None, Default::default()).expect("the cloud backend")
    }

    /// Returns the release's prover over the first proof's backend.
    pub(super) fn prover(&self) -> Prover {
        Prover::release(Arc::new(self.backend(FIRST)), 1)
    }

    /// Returns the proof's log that the first backend's instance uploaded for `statement`, written to a file in the
    /// work directory. The proof's `done` object holds the instance's name, under which its log is.
    pub(super) fn log(&self, statement: &[u8]) -> PathBuf {
        let done = self.object(statement, "done").expect("the proof's done object");
        let name = String::from_utf8(done).expect("an instance's name");
        let log = self.object(statement, &format!("{name}/prove.log")).unwrap_or_default();
        let path = self.work.join("prove.log");
        std::fs::write(&path, log).expect("the proof's log");
        path
    }

    /// Returns the input the backend uploaded for `statement`.
    pub(super) fn input(&self, statement: &[u8]) -> Option<Vec<u8>> {
        self.object(statement, "input")
    }

    /// Checks that no instance runs, and that each proof tried the GPU type before the CPU one.
    pub(super) fn check_clean(&self) {
        assert!(self.stand_in.instances().is_empty(), "instances still running: {:?}", self.stand_in.instances());
        let tried: Vec<String> = self.stand_in.insertions().into_iter().map(|(_, machine_type)| machine_type).collect();
        assert_eq!(tried, [GPU, CPU, GPU, CPU], "the GPU type first, then the CPU type, for each proof");
    }

    /// Returns the object `name` under the first backend's prefix of `statement`'s proof.
    fn object(&self, statement: &[u8], name: &str) -> Option<Vec<u8>> {
        let hash = hex::encode(keccak256(statement));
        self.stand_in.object(BUCKET, &format!("{FIRST}/{hash}/{name}"))
    }
}
