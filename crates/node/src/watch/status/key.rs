//! This module holds the watcher's status key, which signs the watcher's status. The key is a hybrid pair of a
//! secp256k1 key and an ML-DSA-65 key. The watcher makes the pair on its first start and stores it in
//! `<data_dir>/status-key.json`, which only the file's owner can read. The pair is separate from `[prove]`'s account
//! key. It signs only statuses, and it holds no funds.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};

use crate::tee::{EnclaveKey, random_secret};

/// The file's name in the data directory.
pub(in crate::watch) const KEY_FILE: &str = "status-key.json";

/// The file's content, which is the secp256k1 scalar and the ML-DSA-65 seed, each as 64 hex digits.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    signing: String,
    ml_dsa_seed: String,
}

/// The status key, loaded or made.
pub(in crate::watch) struct StatusKey {
    key: EnclaveKey,
}

impl StatusKey {
    /// Loads the key that `dir` stores, or makes one and stores it there when the directory holds none. A new key's
    /// file appears only once it is written whole and synced, and only its owner can read it.
    /// Error cases:
    /// - the file cannot be read or written, or another user can read it
    /// - the file holds no key, or one that does not load
    pub(in crate::watch) fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        let path = path_in(dir);
        let stored = match std::fs::read(&path) {
            Ok(bytes) => {
                let mode = std::fs::metadata(&path).with_context(|| format!("reading {}", path.display()))?;
                ensure!(
                    mode.permissions().mode() & 0o077 == 0,
                    "{} can be read by users other than its owner: make it readable by its owner alone",
                    path.display()
                );
                serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let stored = Stored { signing: hex::encode(fresh_scalar()), ml_dsa_seed: hex::encode(random_secret()) };
                write_new(&path, &serde_json::to_vec(&stored).expect("a key's JSON"))?;
                stored
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let (signing, seed) = (secret(&stored.signing, "signing")?, secret(&stored.ml_dsa_seed, "ml_dsa_seed")?);
        // The status key derives nothing from the third secret, which the enclave's key uses for its journal.
        let key = EnclaveKey::from_secrets(&signing, &seed, [0; 32])
            .with_context(|| format!("the key in {} does not load", path.display()))?;
        Ok(Self { key })
    }

    /// Returns the pair's address.
    pub(in crate::watch) fn address(&self) -> [u8; 20] {
        self.key.address()
    }

    /// Returns the pair's ML-DSA-65 public key.
    pub(in crate::watch) fn pq_public_key(&self) -> &engine_wire::PqPublicKey {
        self.key.pq_public_key()
    }

    /// Signs `digest` with both keys. Returns the ECDSA signature as `0x` hex and the ML-DSA-65 signature as base64.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(in crate::watch) fn sign(&self, digest: [u8; 32]) -> anyhow::Result<(String, String)> {
        let signed = self.key.sign_hybrid(digest)?;
        Ok((signed.ecdsa, signed.pq))
    }
}

/// Returns the key file's path in `dir`.
pub(in crate::watch) fn path_in(dir: &Path) -> PathBuf {
    dir.join(KEY_FILE)
}

/// Returns a secp256k1 scalar from the OS random source. A draw that is no valid scalar, which is rare, is drawn again.
fn fresh_scalar() -> [u8; 32] {
    loop {
        let scalar = random_secret();
        if k256::ecdsa::SigningKey::from_bytes(&scalar.into()).is_ok() {
            return scalar;
        }
    }
}

/// Returns the 32 bytes that the file's `field` gives in hex.
/// Error cases:
/// - it is not 64 hex digits
fn secret(text: &str, field: &str) -> anyhow::Result<[u8; 32]> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(text, &mut bytes).with_context(|| format!("the status key's {field} is not 64 hex digits"))?;
    Ok(bytes)
}

/// Writes `bytes` to a new file at `path`, which only its owner can read and write. The bytes go to a temporary file
/// first, which is synced and then linked at `path`. A crash part way therefore leaves no partial key at `path`, and
/// the link never replaces a key that is already there.
/// Error cases:
/// - `path` exists, or the file or its directory cannot be written or synced
fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let dir = path.parent().context("the key file has a directory")?;
    let temporary = dir.join(format!("{KEY_FILE}.{}.tmp", std::process::id()));
    // A temporary file that an earlier crash left is not a key, and is replaced.
    let _ = std::fs::remove_file(&temporary);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("creating {}", temporary.display()))?;
    file.write_all(bytes).and_then(|()| file.sync_all()).with_context(|| format!("writing {}", temporary.display()))?;
    let linked = std::fs::hard_link(&temporary, path).with_context(|| format!("creating {}", path.display()));
    let _ = std::fs::remove_file(&temporary);
    linked?;
    File::open(dir).and_then(|dir| dir.sync_all()).with_context(|| format!("syncing {}", dir.display()))
}
