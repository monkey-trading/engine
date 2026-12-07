//! Where `engine admin` takes the operator's keys from: the ECDSA half from a Ledger, or from a key file or the
//! environment as a development option; and, for an operator whose ML-DSA-65 key the config names, the ML-DSA-65
//! half from its passphrase-encrypted file, whose passphrase comes from a file, the environment or the terminal.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::Args;
use engine_core::auth::Operator;

use crate::admin::input::{self, KeyEnv};
use crate::admin::ledger::{self, DerivationPath};
use crate::admin::pq_file;
use crate::admin::signer::{AdminSigner, PqKey};

/// The operator's keys, beside `--key-file`.
#[derive(Args)]
pub struct KeyArgs {
    /// Sign the ECDSA half on a Ledger through its Ethereum app, in place of a key file: the operator confirms each
    /// signature on the device. Needs a build with the `ledger` feature.
    #[arg(long)]
    ledger: bool,
    /// The derivation path of the operator's key on the Ledger.
    #[arg(long, default_value = ledger::DEFAULT_PATH)]
    ledger_path: DerivationPath,
    /// The operator's ML-DSA-65 key: the passphrase-encrypted file `pq-keygen` writes. An operator whose key the
    /// config names in `operator.pq_public_key` signs every command with it. Without it, `OPERATOR_PQ_KEY_FILE`
    /// names the file.
    #[arg(long)]
    pq_key_file: Option<PathBuf>,
    /// A file holding the ML-DSA-65 key file's passphrase, for a worker that runs unattended. Without it,
    /// `OPERATOR_PQ_PASSPHRASE_FILE` names one, or `OPERATOR_PQ_PASSPHRASE` holds it, or the terminal asks for it.
    #[arg(long)]
    pq_passphrase_file: Option<PathBuf>,
}

impl KeyArgs {
    /// The operator's signer: the ECDSA half from the Ledger, or from `key_file` and `env` as `--key-file` reads
    /// it; and, when the configured operator names an ML-DSA-65 key or `rotated` is given with a key file, the
    /// ML-DSA-65 half from its file.
    /// Error cases:
    /// - the ECDSA key is missing or malformed, or the Ledger cannot be reached (see `Ledger::open`)
    /// - the configured operator names an ML-DSA-65 key and no key file is given
    /// - the key file does not open under its passphrase (see `pq_file::read`)
    pub(crate) async fn signer(
        &self,
        configured: &Operator,
        key_file: Option<&Path>,
        rotated: bool,
        env: KeyEnv,
    ) -> anyhow::Result<AdminSigner> {
        if configured.pq_key_id.is_some() && !rotated && self.pq_file(&env).is_none() {
            bail!(
                "the config names the operator's ML-DSA-65 key (operator.pq_public_key), which signs every command: pass \
                 --pq-key-file, or set OPERATOR_PQ_KEY_FILE"
            );
        }
        self.signer_as_itself(key_file, env).await
    }

    /// A signer of whatever keys the command line gives, held to no configured operator: the ECDSA half as `signer`
    /// takes it, and the ML-DSA-65 half when a key file is given.
    /// Error cases:
    /// - see `signer`
    pub(crate) async fn signer_as_itself(&self, key_file: Option<&Path>, env: KeyEnv) -> anyhow::Result<AdminSigner> {
        let pq = self.pq_file(&env).map(|file| self.read_pq(&file, &env)).transpose()?;
        if self.ledger {
            let transport = ledger_transport().await?;
            let ledger = ledger::Ledger::open(transport, self.ledger_path.clone()).await?;
            return Ok(AdminSigner::from_ledger(ledger, pq));
        }
        Ok(AdminSigner::from_key(input::resolve_key(key_file, env)?, pq))
    }

    /// The ML-DSA-65 key file the command line or `env` names.
    fn pq_file(&self, env: &KeyEnv) -> Option<PathBuf> {
        self.pq_key_file.clone().or_else(|| env.pq_key_file.clone())
    }

    /// The passphrase file the command line or `env` names, which `pq-keygen` reads in place of the terminal.
    pub(crate) fn passphrase_file(&self, env: &KeyEnv) -> Option<PathBuf> {
        self.pq_passphrase_file.clone().or_else(|| env.pq_passphrase_file.clone())
    }

    /// The ML-DSA-65 key in `file`, under the passphrase this command line or `env` gives, or the terminal's.
    /// Error cases:
    /// - see `pq_file::read`
    fn read_pq(&self, file: &Path, env: &KeyEnv) -> anyhow::Result<PqKey> {
        let passphrase = match self.passphrase_file(env) {
            Some(path) => pq_file::Passphrase::from_file(&path)?,
            None => match &env.pq_passphrase {
                Some(passphrase) => passphrase.clone(),
                None => pq_file::Passphrase::prompt(&format!("passphrase of {}: ", file.display()))?,
            },
        };
        pq_file::read(file, &passphrase).with_context(|| format!("opening {}", file.display()))
    }
}

/// The Ledger the operator's computer reaches over USB.
/// Error cases:
/// - no Ledger is connected, or this build has no Ledger support
#[cfg(feature = "ledger")]
async fn ledger_transport() -> anyhow::Result<Box<dyn ledger::Transport>> {
    Ok(Box::new(ledger::hid::Hid::connect().await?))
}

/// The Ledger the operator's computer reaches over USB, which this build cannot.
/// Error cases:
/// - always: this build has no Ledger support
#[cfg(not(feature = "ledger"))]
async fn ledger_transport() -> anyhow::Result<Box<dyn ledger::Transport>> {
    bail!("this build of engine has no Ledger support: build it with `--features ledger`")
}
