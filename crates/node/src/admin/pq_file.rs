//! The operator's ML-DSA-65 key file: the key's 32-byte seed, FIPS 204's ξ, encrypted under a passphrase only the
//! operator knows, beside the public key it derives, in clear, so a config and a rotation can read it without the
//! passphrase. `engine admin pq-keygen` writes it, owner-only, and every signing command decrypts it in memory and
//! writes nothing back.
//!
//! The passphrase derives a 256-bit key by scrypt, memory-hard so a stolen file costs a guesser memory as well as
//! time, under a random salt and the cost the file records; AES-256-GCM, AWS-LC's, encrypts the seed under it with a
//! random nonce, its tag covering the format and the public key, so neither moves to another file's seed. A
//! wrong passphrase and an altered file fail alike, and the seed must derive the public key the file names.

use std::fmt;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use alloy::primitives::keccak256;
use anyhow::{Context, ensure};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use engine_core::eip712::B256;
use engine_core::hybrid::PqPublicKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::admin::signer::PqKey;

/// The file's format, which its tag covers.
const FORMAT: &str = "engine.operator-pq-key.v1";
/// The scrypt cost `pq-keygen` writes: 2^18 blocks of 128 r bytes, 256 MiB, about a second on a laptop.
const KEYGEN_LOG_N: u8 = 18;
const KEYGEN_R: u32 = 8;
const KEYGEN_P: u32 = 1;
/// The most memory and work a file may ask its reader for: 2^20 blocks of 1 KiB, 1 GiB, at two passes.
const MAX_LOG_N: u8 = 20;
const MAX_R: u32 = 8;
const MAX_P: u32 = 2;
/// The shortest passphrase `pq-keygen` takes.
const MIN_PASSPHRASE_CHARS: usize = 12;
/// The most a key file may hold.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// A passphrase, cleared from memory when dropped. `Debug` hides it.
#[derive(Clone)]
pub struct Passphrase(Zeroizing<String>);

/// The key file, as written.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    format: String,
    /// The public key, standard base64, as `operator.pq_public_key` takes it.
    public_key: String,
    /// Its id, keccak-256 of the public key, which the log records.
    key_id: B256,
    kdf: Scrypt,
    /// The AES-256-GCM nonce, hex.
    nonce: String,
    /// The seed encrypted, then the tag, hex.
    ciphertext: String,
}

/// The scrypt cost and salt the passphrase's key derives under.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scrypt {
    log_n: u8,
    r: u32,
    p: u32,
    /// 32 random bytes, hex.
    salt: String,
}

impl fmt::Debug for Passphrase {
    /// Redacted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Passphrase(<redacted>)")
    }
}

impl Passphrase {
    /// `text`, as `OPERATOR_PQ_PASSPHRASE` holds it.
    pub fn new(text: String) -> Self {
        Self(Zeroizing::new(text))
    }

    /// The passphrase in `path`'s first line.
    /// Error cases:
    /// - the file cannot be read
    pub(crate) fn from_file(path: &Path) -> anyhow::Result<Self> {
        let file = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let mut line = Zeroizing::new(String::new());
        BufReader::new(file).read_line(&mut line).with_context(|| format!("reading {}", path.display()))?;
        Ok(Self::new(line.trim_end_matches(['\r', '\n']).to_owned()))
    }

    /// The passphrase typed at the terminal after `prompt`, without echo.
    /// Error cases:
    /// - there is no terminal, or it cannot be read
    pub(crate) fn prompt(prompt: &str) -> anyhow::Result<Self> {
        terminal::read_hidden(prompt).map(Self::new)
    }
}

/// Writes a new ML-DSA-65 key into `out`, owner-only, under the passphrase `passphrase_file` holds, or that the
/// terminal gives twice, and prints its public key and id.
/// Error cases:
/// - `out` exists, or cannot be written
/// - the passphrase is shorter than 12 characters, or the two typed differ
/// - AWS-LC's random source or key derivation fails
pub(crate) fn keygen(out: &Path, passphrase_file: Option<&Path>) -> anyhow::Result<()> {
    let passphrase = match passphrase_file {
        Some(path) => Passphrase::from_file(path)?,
        None => {
            let first = Passphrase::prompt("passphrase for the new ML-DSA-65 key: ")?;
            let again = Passphrase::prompt("the same passphrase again: ")?;
            ensure!(*first.0 == *again.0, "the two passphrases differ");
            first
        }
    };
    ensure!(
        passphrase.0.chars().count() >= MIN_PASSPHRASE_CHARS,
        "the passphrase has fewer than {MIN_PASSPHRASE_CHARS} characters"
    );
    let mut seed = Zeroizing::new([0u8; 32]);
    SystemRandom::new().fill(&mut *seed).map_err(|_| anyhow::anyhow!("the random source failed"))?;
    let key = PqKey::from_seed(&seed)?;
    let text = encrypt(&seed, key.public_key(), &passphrase, (KEYGEN_LOG_N, KEYGEN_R, KEYGEN_P))?;
    write_new(out, &text)?;
    println!("wrote {}, owner-only; keep it and its passphrase apart, each backed up", out.display());
    println!("ML-DSA-65 key id: {}", key.public_key().key_id());
    println!("{}", config_line(key.public_key()));
    Ok(())
}

/// The line that names `public` inside a config's `[operator]` table, as `pq-keygen` prints it.
fn config_line(public: &PqPublicKey) -> String {
    format!("pq_public_key = \"{}\"", BASE64.encode(public.as_bytes()))
}

/// The ML-DSA-65 key in the file at `path`, decrypted under `passphrase`.
/// Error cases:
/// - the file cannot be read, is not a key file, or asks for more memory or work than `MAX_LOG_N`, `MAX_R`, `MAX_P`
/// - the passphrase is wrong or the file was altered, which fail alike
/// - the seed does not derive the public key the file names
pub(crate) fn read(path: &Path, passphrase: &Passphrase) -> anyhow::Result<PqKey> {
    let file = parse(path)?;
    let public = public_key(&file)?;
    let Scrypt { log_n, r, p, salt } = &file.kdf;
    ensure!(
        *log_n <= MAX_LOG_N && *r <= MAX_R && *p <= MAX_P,
        "the file asks for scrypt at 2^{log_n}, r {r}, p {p}, past 2^{MAX_LOG_N}, r {MAX_R}, p {MAX_P}"
    );
    let key = derive(passphrase, &hex_bytes(salt, "salt")?, (*log_n, *r, *p))?;
    let nonce: [u8; NONCE_LEN] = hex_bytes(&file.nonce, "nonce")?.try_into().map_err(|_| anyhow::anyhow!("nonce"))?;
    let mut sealed = Zeroizing::new(hex_bytes(&file.ciphertext, "ciphertext")?);
    let seed = key
        .open_in_place(Nonce::assume_unique_for_key(nonce), aad(&public), &mut sealed)
        .map_err(|_| anyhow::anyhow!("the passphrase is wrong, or the file was altered"))?;
    let seed: Zeroizing<[u8; 32]> =
        Zeroizing::new(seed.try_into().map_err(|_| anyhow::anyhow!("the file holds no 32-byte seed"))?);
    let key = PqKey::from_seed(&seed)?;
    ensure!(*key.public_key() == public, "the file's seed does not derive the public key it names");
    Ok(key)
}

/// The public key a key file names, read without its passphrase, as `rotate-operator --new-pq-key-file` names it.
/// Error cases:
/// - the file cannot be read, or is not a key file (see `parse`)
pub(crate) fn read_public_key(path: &Path) -> anyhow::Result<PqPublicKey> {
    public_key(&parse(path)?)
}

/// The id of the ML-DSA-65 key in the key file `path`, once the key opens under its passphrase, `passphrase_file`'s
/// first line or else the terminal's, and signs a digest that its public key verifies: a rotation names only a key
/// the operator holds, since no handover could replace a pair nobody can open.
/// Error cases:
/// - the passphrase cannot be read, or the file does not open under it (see `read`)
/// - the key's signature does not verify, which a sound key file never gives
pub(crate) fn prove_possession(path: &Path, passphrase_file: Option<&Path>) -> anyhow::Result<B256> {
    let passphrase = match passphrase_file {
        Some(file) => Passphrase::from_file(file)?,
        None => Passphrase::prompt(&format!("passphrase of the new key {}: ", path.display()))?,
    };
    let key = read(path, &passphrase).with_context(|| format!("opening {}", path.display()))?;
    let (digest, id) = (keccak256(b"engine.operator-pq-key.possession"), key.public_key().key_id());
    ensure!(key.sign(digest)?.verifies(id, digest), "the key in {} does not verify its own signature", path.display());
    Ok(id)
}

/// `seed` encrypted for `public` under `passphrase` at scrypt cost `(log_n, r, p)`, as the file's JSON.
/// Error cases:
/// - AWS-LC's random source fails, or the cost is not one scrypt takes
pub(crate) fn encrypt(
    seed: &[u8; 32],
    public: &PqPublicKey,
    passphrase: &Passphrase,
    (log_n, r, p): (u8, u32, u32),
) -> anyhow::Result<String> {
    let random = SystemRandom::new();
    let (mut salt, mut nonce) = ([0u8; 32], [0u8; NONCE_LEN]);
    random.fill(&mut salt).and_then(|()| random.fill(&mut nonce)).map_err(|_| anyhow::anyhow!("random source"))?;
    let key = derive(passphrase, &salt, (log_n, r, p))?;
    let mut sealed = Zeroizing::new(seed.to_vec());
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), aad(public), &mut *sealed)
        .map_err(|_| anyhow::anyhow!("AES-256-GCM failed"))?;
    let file = KeyFile {
        format: FORMAT.to_owned(),
        public_key: BASE64.encode(public.as_bytes()),
        key_id: public.key_id(),
        kdf: Scrypt { log_n, r, p, salt: hex::encode(salt) },
        nonce: hex::encode(nonce),
        ciphertext: hex::encode(&*sealed),
    };
    Ok(format!("{}\n", serde_json::to_string_pretty(&file).context("encoding the key file")?))
}

/// The key file at `path`.
/// Error cases:
/// - it cannot be read, is too large, does not parse, or names another format
fn parse(path: &Path) -> anyhow::Result<KeyFile> {
    let len = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
    ensure!(len <= MAX_FILE_BYTES, "{} is {len} bytes, more than a key file holds", path.display());
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: KeyFile = serde_json::from_str(&text).with_context(|| format!("{} is not a key file", path.display()))?;
    ensure!(file.format == FORMAT, "{} is a {} file, not {FORMAT}", path.display(), file.format);
    Ok(file)
}

/// The public key `file` names, which must have the id it records.
/// Error cases:
/// - it is not base64 of 1,952 bytes, or its id is not the one recorded
fn public_key(file: &KeyFile) -> anyhow::Result<PqPublicKey> {
    let bytes = BASE64.decode(&file.public_key).ok().and_then(|bytes| PqPublicKey::from_bytes(&bytes));
    let key = bytes.context("the file's public key is not base64 of an ML-DSA-65 public key")?;
    ensure!(key.key_id() == file.key_id, "the file's public key does not have the id it records");
    Ok(key)
}

/// The AES-256-GCM key `passphrase` derives under `salt` at scrypt cost `(log_n, r, p)`.
/// Error cases:
/// - the cost is not one scrypt takes
fn derive(passphrase: &Passphrase, salt: &[u8], (log_n, r, p): (u8, u32, u32)) -> anyhow::Result<LessSafeKey> {
    let params = scrypt::Params::new(log_n, r, p).map_err(|e| anyhow::anyhow!("scrypt cost: {e}"))?;
    let mut key = Zeroizing::new([0u8; 32]);
    scrypt::scrypt(passphrase.0.as_bytes(), salt, &params, &mut *key).map_err(|e| anyhow::anyhow!("scrypt: {e}"))?;
    let key = UnboundKey::new(&AES_256_GCM, &*key).map_err(|_| anyhow::anyhow!("an AES-256 key"))?;
    Ok(LessSafeKey::new(key))
}

/// What the tag covers beside the seed: the format and the public key.
fn aad(public: &PqPublicKey) -> Aad<Vec<u8>> {
    let mut aad = FORMAT.as_bytes().to_vec();
    aad.extend_from_slice(public.as_bytes());
    Aad::from(aad)
}

/// The bytes `text` holds in hex, named `what` in a refusal.
/// Error cases:
/// - it is not hex
fn hex_bytes(text: &str, what: &str) -> anyhow::Result<Vec<u8>> {
    hex::decode(text).with_context(|| format!("the file's {what} is not hex"))
}

/// Writes `text` to `path`, which must not exist, readable and writable by its owner alone.
/// Error cases:
/// - `path` exists, or cannot be created or written
fn write_new(path: &Path, text: &str) -> anyhow::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).with_context(|| match path.exists() {
        true => format!("{} exists; pq-keygen never overwrites a key", path.display()),
        false => format!("creating {}", path.display()),
    })?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", path.display()))
}

/// The terminal's hidden input.
mod terminal {
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Write};

    use anyhow::{Context, bail};

    /// A line typed at the controlling terminal after `prompt`, with its echo off.
    /// Error cases:
    /// - there is no terminal, or it cannot be read or set
    #[cfg(unix)]
    pub(super) fn read_hidden(prompt: &str) -> anyhow::Result<String> {
        use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
        use zeroize::Zeroizing;
        let tty = OpenOptions::new().read(true).write(true).open("/dev/tty").context(
            "no terminal to ask for the passphrase on: pass --pq-passphrase-file or set OPERATOR_PQ_PASSPHRASE_FILE",
        )?;
        let before = tcgetattr(&tty).context("reading the terminal's settings")?;
        let mut hidden = before.clone();
        hidden.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(&tty, SetArg::TCSANOW, &hidden).context("turning the terminal's echo off")?;
        let read = (|| {
            write!(&tty, "{prompt}")?;
            let mut line = Zeroizing::new(String::new());
            BufReader::new(&tty).read_line(&mut line)?;
            writeln!(&tty)?;
            std::io::Result::Ok(line)
        })();
        tcsetattr(&tty, SetArg::TCSANOW, &before).context("restoring the terminal's echo")?;
        let line = read.context("reading the passphrase")?;
        if line.is_empty() {
            bail!("no passphrase was typed");
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    /// No terminal input outside Unix.
    /// Error cases:
    /// - always
    #[cfg(not(unix))]
    pub(super) fn read_hidden(_: &str) -> anyhow::Result<String> {
        bail!("pass --pq-passphrase-file or set OPERATOR_PQ_PASSPHRASE_FILE")
    }
}

#[cfg(test)]
pub(crate) mod tests;

/// A key file for the tests and development: `seed`'s key, encrypted under `passphrase` at a cost a test pays
/// quickly, written to `dir`.
#[cfg(test)]
pub(crate) fn write_for_test(dir: &Path, seed: [u8; 32], passphrase: &str) -> std::path::PathBuf {
    let key = PqKey::from_seed(&seed).expect("a seed derives a key");
    let text = encrypt(&seed, key.public_key(), &Passphrase::new(passphrase.into()), (10, 8, 1)).expect("encrypts");
    let path = dir.join(format!("operator-pq-{:02x}.json", seed[0]));
    std::fs::write(&path, text).expect("writes the key file");
    path
}
