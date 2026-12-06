//! The operator's ECDSA half on a Ledger, through the device's Ethereum app. Every surface the operator signs is
//! EIP-712 typed data, which the app signs from its two hashes, the domain separator and the struct hash, so the
//! device shows both before the operator confirms (the app's EIP-712 "v0" signing; the app needs blind signing on).
//! The address comes from the app at the same derivation path, and each signature is recovered and checked
//! against it before it is used. The transport carries APDUs to the device: USB HID behind the `ledger` feature,
//! and a stand-in in the tests, which never touch a device.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use anyhow::{Context, bail, ensure};
use engine_core::eip712::{self, B256, Signature};
use engine_core::types::AccountId;
use k256::ecdsa::VerifyingKey;
use sha3::{Digest, Keccak256};

/// The Ethereum app's APDU class.
const CLA: u8 = 0xe0;
/// The Ethereum app's instruction that returns the address at a derivation path.
const INS_GET_ADDRESS: u8 = 0x02;
/// The Ethereum app's instruction that signs EIP-712 typed data from its domain separator and struct hash.
const INS_SIGN_EIP712: u8 = 0x0c;
/// The status word of an APDU the app completed.
const SW_OK: u16 = 0x9000;
/// The status word of a request the operator declined on the device.
const SW_DENIED: u16 = 0x6985;
/// The most derivation steps the app takes.
const MAX_PATH_STEPS: usize = 10;
/// The hardened bit of a BIP 32 step.
const HARDENED: u32 = 0x8000_0000;
/// The path Ethereum wallets derive their first account at, `m/44'/60'/0'/0/0`.
pub(crate) const DEFAULT_PATH: &str = "m/44'/60'/0'/0/0";

/// A future the transport returns.
pub(crate) type Exchange<'a> = Pin<Box<dyn Future<Output = anyhow::Result<Answer>> + Send + 'a>>;

/// What carries an APDU to the device and its answer back.
pub(crate) trait Transport: Send + Sync {
    /// Sends one APDU and waits for the device's answer: its data and its status word.
    /// Error cases:
    /// - the device cannot be reached, or does not answer
    fn exchange<'a>(&'a self, apdu: Vec<u8>) -> Exchange<'a>;
}

/// A device's answer to one APDU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Answer {
    pub data: Vec<u8>,
    pub status: u16,
}

/// A BIP 32 derivation path, as the app takes it: up to ten steps, each with its hardened bit.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DerivationPath(Vec<u32>);

/// The operator's key on a Ledger: the transport to it, the path of the key, and the address the app gave there.
pub(crate) struct Ledger {
    transport: Box<dyn Transport>,
    path: DerivationPath,
    address: AccountId,
}

impl fmt::Debug for DerivationPath {
    /// `m/44'/60'/0'/0/0`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("m")?;
        for step in &self.0 {
            let hardened = if step & HARDENED != 0 { "'" } else { "" };
            write!(f, "/{}{hardened}", step & !HARDENED)?;
        }
        Ok(())
    }
}

impl std::str::FromStr for DerivationPath {
    type Err = anyhow::Error;

    /// Parses `m/44'/60'/0'/0/0`, a step hardened by `'` or `h`.
    /// Error cases:
    /// - it does not start with `m/`, has no steps or more than ten, or a step is not a number below 2^31
    fn from_str(text: &str) -> anyhow::Result<Self> {
        let steps = text.strip_prefix("m/").context("a derivation path starts with m/")?;
        let path = steps
            .split('/')
            .map(|step| {
                let (number, hardened) = match step.strip_suffix(['\'', 'h']) {
                    Some(number) => (number, HARDENED),
                    None => (step, 0),
                };
                let number: u32 = number.parse().with_context(|| format!("{step} is not a derivation step"))?;
                ensure!(number < HARDENED, "{step} is not below 2^31");
                Ok(number | hardened)
            })
            .collect::<anyhow::Result<Vec<u32>>>()?;
        ensure!((1..=MAX_PATH_STEPS).contains(&path.len()), "a derivation path has 1 to {MAX_PATH_STEPS} steps");
        Ok(Self(path))
    }
}

impl DerivationPath {
    /// The path as the app reads it: the number of steps, then each step big-endian.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![u8::try_from(self.0.len()).expect("at most ten steps")];
        self.0.iter().for_each(|step| bytes.extend(step.to_be_bytes()));
        bytes
    }
}

impl Ledger {
    /// The key at `path` on the device `transport` reaches, by the address the app gives for it.
    /// Error cases:
    /// - the device does not answer, the Ethereum app is not open, or its answer does not decode
    /// - the address it names is not its public key's
    pub(crate) async fn open(transport: Box<dyn Transport>, path: DerivationPath) -> anyhow::Result<Self> {
        let answer = transport.exchange(apdu(INS_GET_ADDRESS, &path.encode())).await?;
        let data = ok(answer, "reading the address")?;
        let address = decode_address(&data)?;
        Ok(Self { transport, path, address })
    }

    /// The address of the key on the device.
    pub(crate) fn address(&self) -> AccountId {
        self.address
    }

    /// The device's signature over the EIP-712 digest of `separator` and `struct_hash`, once the operator confirms
    /// it on the device.
    /// Error cases:
    /// - the device does not answer, the operator declines, or the answer does not decode
    /// - the signature is not this key's over that digest
    pub(crate) async fn sign_typed(&self, separator: B256, struct_hash: B256) -> anyhow::Result<Signature> {
        let mut data = self.path.encode();
        data.extend_from_slice(separator.as_slice());
        data.extend_from_slice(struct_hash.as_slice());
        eprintln!("confirm on the Ledger: domain hash {separator}, message hash {struct_hash}, for {:?}", self.path);
        let answer = self.transport.exchange(apdu(INS_SIGN_EIP712, &data)).await?;
        let bytes = ok(answer, "signing")?;
        ensure!(bytes.len() == 65, "the device returned {} bytes for a signature, not 65", bytes.len());
        // The app answers v, r, s; the log keeps r, s, v.
        let mut signature = [0u8; 65];
        signature[..64].copy_from_slice(&bytes[1..]);
        signature[64] = bytes[0];
        let signature = Signature::from(signature);
        let digest = typed_digest(separator, struct_hash);
        ensure!(
            eip712::recover(&digest, &signature) == Some(self.address),
            "the device's signature does not recover to its address {}",
            self.address
        );
        Ok(signature)
    }
}

/// The EIP-712 digest of `separator` and `struct_hash`: keccak-256 of `0x19 0x01 ‖ separator ‖ struct_hash`.
pub(crate) fn typed_digest(separator: B256, struct_hash: B256) -> B256 {
    let mut hash = Keccak256::new();
    hash.update([0x19, 0x01]);
    hash.update(separator);
    hash.update(struct_hash);
    B256::from(<[u8; 32]>::from(hash.finalize()))
}

/// An Ethereum app APDU: `ins` with no display (`p1` 0) and no chain code (`p2` 0), carrying `data`.
fn apdu(ins: u8, data: &[u8]) -> Vec<u8> {
    let mut bytes = vec![CLA, ins, 0, 0, u8::try_from(data.len()).expect("a path and two hashes fit an APDU")];
    bytes.extend_from_slice(data);
    bytes
}

/// The data of an answer the app completed, `doing` what for a refusal.
/// Error cases:
/// - the operator declined, or another status word
fn ok(answer: Answer, doing: &str) -> anyhow::Result<Vec<u8>> {
    match answer.status {
        SW_OK => Ok(answer.data),
        SW_DENIED => bail!("{doing}: declined on the Ledger"),
        status => bail!(
            "{doing}: the Ledger answered status 0x{status:04x}; unlock it, open its Ethereum app and turn on blind \
             signing"
        ),
    }
}

/// The address in the app's answer to `INS_GET_ADDRESS`: the public key's length and its uncompressed point,
/// then the address's length and the address in hex.
/// Error cases:
/// - the answer is cut short, the key is not a secp256k1 point, or the address it names is not the key's
fn decode_address(data: &[u8]) -> anyhow::Result<AccountId> {
    let (key, rest) = split_prefixed(data).context("the device's answer holds no public key")?;
    let (named, _) = split_prefixed(rest).context("the device's answer holds no address")?;
    let key = VerifyingKey::from_sec1_bytes(key).context("the device's public key is not a secp256k1 point")?;
    let address = eip712::address(&key);
    let named = std::str::from_utf8(named).context("the device's address is not text")?;
    ensure!(
        named.to_ascii_lowercase() == hex::encode(address.0),
        "the device names address {named}, which is not its public key's {address}"
    );
    Ok(address)
}

/// The bytes a one-byte length prefixes at the start of `data`, and the rest.
fn split_prefixed(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&len, rest) = data.split_first()?;
    (rest.len() >= usize::from(len)).then(|| rest.split_at(usize::from(len)))
}

#[cfg(feature = "ledger")]
pub(crate) mod hid;
#[cfg(test)]
pub(crate) mod tests;
