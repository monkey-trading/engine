//! This module holds the configuration of the release's prover, which a replay dispute side proves its games' last
//! steps with. The trading server sets it in `[replay_dispute.prover]`, and `engine watch` in `[dispute.prover]`.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use anyhow::ensure;
use serde::Deserialize;

/// The release's prover, by its backend. A side with no prover proves no step. A game that reaches its proof then ends
/// inconclusive, unless the other side proves it.
#[derive(Debug, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum ProverSection {
    /// Proves on the machine that the side runs on.
    Local(LocalProver),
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

impl ProverSection {
    /// Rejects a prover that can prove nothing.
    /// Error cases:
    /// - a local backend that names no guest
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        let ProverSection::Local(local) = self;
        ensure!(!local.guests.is_empty(), "the local prover's `guests` names no guest program");
        Ok(())
    }
}

/// Returns one, the default number of proofs at once.
fn one() -> NonZeroUsize {
    NonZeroUsize::MIN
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
        let ProverSection::Local(read) = toml::from_str::<ProverSection>(local).unwrap();
        assert_eq!(
            (read.engine_guest, read.guests.len(), read.at_once.get()),
            (PathBuf::from("/bin/engine-guest"), 2, 1)
        );
        assert!(toml::from_str::<ProverSection>(&format!("{local}at_once = 0\n")).is_err(), "no proofs at once");
        assert!(toml::from_str::<ProverSection>(&format!("{local}gpu = true\n")).is_err(), "an unknown field");
        let cloud = local.replace("'local'", "'cloud'");
        assert!(toml::from_str::<ProverSection>(&cloud).is_err(), "an unknown backend");
        let none = toml::from_str::<ProverSection>(&local.replace("['/a.elf', '/b.elf']", "[]")).unwrap();
        assert!(none.check().unwrap_err().to_string().contains("no guest"));
    }
}
