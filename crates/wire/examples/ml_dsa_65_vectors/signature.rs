//! The FIPS 204 ML-DSA-65 signature's fields, c̃ (48 bytes) ‖ z (3,200) ‖ h (61), and the encodings the
//! malformed and adversarial cases are built from.

use sha3::Shake256;
use sha3::digest::{ExtendableOutput, Update, XofReader};

pub const SIGNATURE_BYTES: usize = 3309;
pub const Z_OFFSET: usize = 48;
pub const H_OFFSET: usize = 3248;
/// ω, the most hints a signature carries.
pub const OMEGA: usize = 55;
/// γ1, the bound of z's encoding: a 20-bit field f encodes z = γ1 − f.
pub const GAMMA1: u32 = 1 << 19;
/// β = τ · η.
pub const BETA: u32 = 196;
const TAU: usize = 49;

/// A signature's hints: the indices of each of the six polynomials, in the order encoded.
pub type Hints = [Vec<u8>; 6];

/// The 61 bytes HintBitPack (FIPS 204 Algorithm 20) writes for `hints`, without checking them.
pub fn hint_bytes(hints: &Hints) -> [u8; 61] {
    let mut y = [0u8; 61];
    let mut index = 0;
    for (i, poly) in hints.iter().enumerate() {
        for h in poly {
            y[index] = *h;
            index += 1;
        }
        y[OMEGA + i] = index as u8;
    }
    y
}

/// The hints a well-formed encoding `y` holds.
pub fn hints_of(y: &[u8]) -> Hints {
    let mut start = 0;
    std::array::from_fn(|i| {
        let end = usize::from(y[OMEGA + i]);
        let poly = y[start..end].to_vec();
        start = end;
        poly
    })
}

/// Sets the z field of coefficient `i` to `f`.
pub fn set_z_field(signature: &mut [u8], i: usize, f: u32) {
    let bit = i * 20;
    let at = Z_OFFSET + bit / 8;
    let shift = bit % 8;
    let mut three = u32::from(signature[at]) | u32::from(signature[at + 1]) << 8 | u32::from(signature[at + 2]) << 16;
    three = (three & !(0xf_ffff << shift)) | (f << shift);
    signature[at..at + 3].copy_from_slice(&three.to_le_bytes()[..3]);
}

/// The bytes SampleInBall (FIPS 204 Algorithm 29) squeezes for `c_tilde`: eight of signs, then one per draw.
pub fn sample_in_ball_bytes(c_tilde: &[u8]) -> usize {
    let mut reader = Shake256::default().chain(c_tilde).finalize_xof();
    let mut signs = [0u8; 8];
    reader.read(&mut signs);
    let mut used = 8;
    for i in 256 - TAU..256 {
        loop {
            let mut b = [0u8];
            reader.read(&mut b);
            used += 1;
            if usize::from(b[0]) <= i {
                break;
            }
        }
    }
    used
}

/// The 48-byte c̃ among `trials` derived from `label` whose SampleInBall squeezes the most bytes.
pub fn ground_c_tilde(label: &str, trials: u32) -> ([u8; 48], usize) {
    (0..trials)
        .map(|n| {
            let mut c = [0u8; 48];
            Shake256::default().chain(label.as_bytes()).chain(n.to_le_bytes()).finalize_xof().read(&mut c);
            (c, sample_in_ball_bytes(&c))
        })
        .max_by_key(|(_, used)| *used)
        .expect("at least one trial")
}
