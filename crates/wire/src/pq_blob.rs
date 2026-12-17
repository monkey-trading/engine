//! The expanded key blob the on-chain ML-DSA-65 verifier reads in place, built from a FIPS 204 public key:
//! two halves of 20,160 bytes, each `abi.encode(abi.encode(uint256[][][] A rows), bytes tr,
//! abi.encode(uint256[][] t1))` with A_hat = ExpandA(ρ) and t1_hat = NTT(t1 · 2^13) in FIPS 204's NTT order,
//! eight 32-bit coefficients a word (coefficient 8m + f in bits 32f of word m), and tr = SHAKE256(pk, 64). Half
//! 0 holds rows 0..2 of A and t1[0..2], half 1 rows 3..5 and t1[3..5]. The key store's on-chain expansion
//! (`contracts/src/pq/PqKeyStore.sol`) stores these bytes as contract code, so the code hashes here are the
//! ones it records for the key: a vouch for a standby key names them, rebuilt from the attested key.

use sha3::digest::{ExtendableOutput, Update, XofReader};
use sha3::{Digest, Keccak256, Shake128, Shake256};

use crate::{PQ_PUBLIC_KEY_BYTES, PqPublicKey};

const Q: u32 = 8_380_417;
const N: usize = 256;
/// FIPS 204's 512th root of unity mod q.
const ZETA: u64 = 1753;

/// One polynomial's 256 coefficients.
type Poly = [u32; N];

/// The two halves of `public_key`'s blob.
pub fn halves(public_key: &[u8; PQ_PUBLIC_KEY_BYTES]) -> [Vec<u8>; 2] {
    let rho = &public_key[..32];
    let tr = shake256(public_key, 64);
    let a: Vec<Vec<Poly>> = (0..6u8).map(|r| (0..5u8).map(|s| rej_ntt_poly(rho, s, r)).collect()).collect();
    let t1: Vec<Poly> = (0..6).map(|r| ntt(t1_shifted(public_key, r))).collect();
    [0, 1].map(|h| half(&a[3 * h..3 * h + 3], &tr, &t1[3 * h..3 * h + 3]))
}

/// The keccak-256 of the code SSTORE2 deploys for `half`: a STOP byte, then the half.
pub fn code_hash(half: &[u8]) -> [u8; 32] {
    Keccak256::new().chain_update([0]).chain_update(half).finalize().into()
}

/// The code hashes of `key`'s two blob halves, as `PqKeyStore.blobs` records them once it stores the key.
pub fn code_hashes(key: &PqPublicKey) -> [[u8; 32]; 2] {
    let encoded: &[u8; PQ_PUBLIC_KEY_BYTES] = key.as_bytes().try_into().expect("a PqPublicKey holds 1,952 bytes");
    halves(encoded).map(|half| code_hash(&half))
}

/// SHAKE256 of `input`, `len` bytes of it.
fn shake256(input: &[u8], len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    Shake256::default().chain(input).finalize_xof().read(&mut out);
    out
}

/// RejNTTPoly(ρ ‖ s ‖ r), FIPS 204 Algorithms 30 and 32.
fn rej_ntt_poly(rho: &[u8], s: u8, r: u8) -> Poly {
    let mut reader = Shake128::default().chain(rho).chain([s, r]).finalize_xof();
    let mut poly = [0; N];
    let mut count = 0;
    while count < N {
        let mut b = [0u8; 3];
        reader.read(&mut b);
        let z = u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2] & 0x7f) << 16;
        if z < Q {
            poly[count] = z;
            count += 1;
        }
    }
    poly
}

/// t1[r] · 2^13 from the public key's 10-bit coefficients (FIPS 204 Algorithm 23).
fn t1_shifted(public_key: &[u8; PQ_PUBLIC_KEY_BYTES], r: usize) -> Poly {
    let bytes = &public_key[32 + r * 320..32 + (r + 1) * 320];
    std::array::from_fn(|i| {
        let bit = i * 10;
        let pair = u32::from(bytes[bit / 8]) | u32::from(bytes[bit / 8 + 1]) << 8;
        ((pair >> (bit % 8)) & 0x3ff) << 13
    })
}

/// FIPS 204 Algorithm 41, the forward NTT, on coefficients in [0, q).
fn ntt(mut w: Poly) -> Poly {
    let zetas = zetas();
    let mut m = 0;
    let mut len = 128;
    while len >= 1 {
        for start in (0..N).step_by(2 * len) {
            m += 1;
            let z = zetas[m];
            for j in start..start + len {
                let t = (z * u64::from(w[j + len]) % u64::from(Q)) as u32;
                w[j + len] = (w[j] + Q - t) % Q;
                w[j] = (w[j] + t) % Q;
            }
        }
        len /= 2;
    }
    w
}

/// ζ^brv8(k) mod q for k < 256.
fn zetas() -> [u64; N] {
    std::array::from_fn(|k| {
        let exponent = (k as u8).reverse_bits();
        (0..exponent).fold(1u64, |acc, _| acc * ZETA % u64::from(Q))
    })
}

/// One half: three rows of A, tr and three polynomials of t1, ABI-encoded as the verifier reads them.
fn half(rows: &[Vec<Poly>], tr: &[u8], t1: &[Poly]) -> Vec<u8> {
    let a =
        [word(32), dynamic(rows.iter().map(|row| dynamic(row.iter().map(poly_array).collect())).collect())].concat();
    let t1 = [word(32), dynamic(t1.iter().map(poly_array).collect())].concat();
    let (a, tr, t1) = (bytes(&a), bytes(tr), bytes(&t1));
    [word(96), word(96 + a.len()), word(96 + a.len() + tr.len()), a, tr, t1].concat()
}

/// A polynomial as `uint256[]` of 32 words: its length, then the words.
fn poly_array(poly: &Poly) -> Vec<u8> {
    let words = poly.chunks(8).flat_map(|eight| {
        let mut word = [0u8; 32];
        for (f, c) in eight.iter().enumerate() {
            word[28 - 4 * f..32 - 4 * f].copy_from_slice(&c.to_be_bytes());
        }
        word
    });
    [word(32), words.collect()].concat()
}

/// A dynamic array of dynamic items: its length, each item's offset from the first offset, the items.
fn dynamic(items: Vec<Vec<u8>>) -> Vec<u8> {
    let mut offset = 32 * items.len();
    let mut head = word(items.len());
    for item in &items {
        head.extend(word(offset));
        offset += item.len();
    }
    [head, items.concat()].concat()
}

/// `bytes`: its length, then the bytes padded to a word.
fn bytes(b: &[u8]) -> Vec<u8> {
    let mut out = word(b.len());
    out.extend(b);
    out.resize(32 + b.len().div_ceil(32) * 32, 0);
    out
}

/// `x` as one big-endian ABI word.
fn word(x: usize) -> Vec<u8> {
    let mut w = vec![0; 32];
    w[24..].copy_from_slice(&(x as u64).to_be_bytes());
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code hashes are those of the keys the Foundry harness expands on chain and holds the key store's
    /// record to (`contracts/test/helpers/MlDsa65Harness.sol`), so a vouch names the hashes the store records.
    #[test]
    fn the_code_hashes_are_the_ones_the_key_store_records() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../contracts/test/fixtures/ml-dsa-65/keys.json")).unwrap();
        let hex = |value: &serde_json::Value| hex::decode(value.as_str().unwrap().trim_start_matches("0x")).unwrap();
        let mut checked = 0;
        for key in fixture["keys"].as_array().unwrap().iter().filter(|key| key["expandable"] == true).take(3) {
            let public = PqPublicKey::from_bytes(&hex(&key["pk"])).unwrap();
            let [h0, h1] = code_hashes(&public);
            assert_eq!(h0.to_vec(), hex(&key["codeHash0"]), "half 0's code hash");
            assert_eq!(h1.to_vec(), hex(&key["codeHash1"]), "half 1's code hash");
            checked += 1;
        }
        assert_eq!(checked, 3);
    }
}
