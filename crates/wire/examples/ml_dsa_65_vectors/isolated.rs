//! Cases that test the verifier's encoding and norm rules on their own, under a blob whose A and t1 are
//! zero: there w' = A·z − c·t1·2^13 = 0 for every z and c, so w1 = UseHint(h, 0) is 15 where a hint is
//! set and 0 elsewhere, and a signature's c̃ can be computed for any z and hint encoding. Each c̃ below is
//! what a verifier that skipped the rule under test would recompute, so only the rule refuses it. No FIPS
//! 204 key expands to such a blob, so the Rust implementations cannot be asked; each expected verdict is
//! FIPS 204's rule.

use serde_json::{Value, json};

use crate::blob::shake256;
use crate::signature::{BETA, GAMMA1, Hints, OMEGA, SIGNATURE_BYTES, hint_bytes, set_z_field};

/// The message every isolated case signs, with an empty context.
const MESSAGE: &[u8] = b"engine.e1.isolated";

/// The isolated cases, with the `tr` their blob carries and the message they sign.
pub fn cases() -> Value {
    let tr = shake256(b"engine.e1.isolated.tr", 64);
    let valid_hints: Hints = [vec![3, 200], vec![], vec![], vec![], vec![], vec![0, 255]];
    let full: Hints = std::array::from_fn(|i| {
        let n = if i == 5 { 10 } else { 9 };
        (0..n).map(|k| (k * 25 + i) as u8).collect()
    });
    let duplicate = hint_bytes(&[vec![3, 3, 200], vec![], vec![], vec![], vec![], vec![]]);
    let unsorted = hint_bytes(&[vec![200, 3], vec![], vec![], vec![], vec![], vec![]]);
    let mut padding = hint_bytes(&[vec![3, 200], vec![], vec![], vec![], vec![], vec![]]);
    padding[OMEGA - 1] = 9;
    let mut decreasing = hint_bytes(&[vec![3, 200], vec![], vec![], vec![], vec![], vec![]]);
    decreasing[OMEGA + 1] = 1;
    let mut over_omega = hint_bytes(&[vec![3, 200], vec![], vec![], vec![], vec![], vec![]]);
    over_omega[OMEGA + 5] = 56;
    let lax_mask: Hints = [vec![3, 200], vec![], vec![], vec![], vec![], vec![]];
    let none: Hints = Default::default();

    let last = 5 * 256 - 1;
    let cases = [
        case("z = 0, no hints", &tr, &[], hint_bytes(&none), &none, true),
        case("z = gamma1 - beta - 1 at coefficient 0", &tr, &[(0, BETA + 1)], hint_bytes(&none), &none, true),
        case("z = gamma1 - beta at coefficient 0", &tr, &[(0, BETA)], hint_bytes(&none), &none, false),
        case(
            "z = -(gamma1 - beta - 1) at the last coefficient",
            &tr,
            &[(last, 2 * GAMMA1 - BETA - 1)],
            hint_bytes(&none),
            &none,
            true,
        ),
        case(
            "z = -(gamma1 - beta) at the last coefficient",
            &tr,
            &[(last, 2 * GAMMA1 - BETA)],
            hint_bytes(&none),
            &none,
            false,
        ),
        case("z = gamma1 (field 0)", &tr, &[(7, 0)], hint_bytes(&none), &none, false),
        case("z field 2^20 - 1", &tr, &[(7, (1 << 20) - 1)], hint_bytes(&none), &none, false),
        case("four hints, well formed", &tr, &[], hint_bytes(&valid_hints), &valid_hints, true),
        case("55 hints, well formed", &tr, &[], hint_bytes(&full), &full, true),
        case("a repeated hint index", &tr, &[], duplicate, &lax_mask, false),
        case("hint indices out of order", &tr, &[], unsorted, &lax_mask, false),
        case("a nonzero unused hint byte", &tr, &[], padding, &lax_mask, false),
        case("hint counts decreasing", &tr, &[], decreasing, &lax_mask, false),
        case("a hint count above omega", &tr, &[], over_omega, &lax_mask, false),
    ];
    json!({ "tr": hex0x(&tr), "msg": hex0x(MESSAGE), "cases": cases })
}

/// One case: every z field γ1 (z = 0) but those `fields` sets, the hint bytes `h`, and the c̃ a verifier
/// recomputes when it reads `mask` as the hints.
fn case(name: &str, tr: &[u8], fields: &[(usize, u32)], h: [u8; 61], mask: &Hints, expected: bool) -> Value {
    let mut signature = vec![0u8; SIGNATURE_BYTES];
    for i in 0..5 * 256 {
        set_z_field(&mut signature, i, GAMMA1);
    }
    for (i, f) in fields {
        set_z_field(&mut signature, *i, *f);
    }
    signature[SIGNATURE_BYTES - 61..].copy_from_slice(&h);
    let m_prime = [&[0u8, 0][..], MESSAGE].concat();
    let mu = shake256(&[tr, &m_prime].concat(), 64);
    let c_tilde = shake256(&[mu.as_slice(), &w1_encode(mask)].concat(), 48);
    signature[..48].copy_from_slice(&c_tilde);
    json!({ "name": name, "sig": hex0x(&signature), "expected": expected })
}

/// w1Encode(UseHint(h, 0)) (FIPS 204 Algorithms 28 and 40): 4 bits a coefficient, 15 where hinted.
fn w1_encode(mask: &Hints) -> Vec<u8> {
    mask.iter()
        .flat_map(|poly| {
            let mut w1 = [0u8; 256];
            for i in poly {
                w1[usize::from(*i)] = 15;
            }
            (0..128).map(move |k| w1[2 * k] | w1[2 * k + 1] << 4).collect::<Vec<_>>()
        })
        .collect()
}

/// `bytes` as `0x` hex.
pub fn hex0x(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}
