//! The cases this generator makes: signatures by each implementation under random keys, malformed
//! signatures, the inputs that cost the verifier most, and a signature that verifies only under a blob
//! that is not its key's expansion.

use serde_json::{Value, json};

use crate::blob::shake256;
use crate::book::{Book, Case};
use crate::isolated::hex0x;
use crate::rust_impls::{KeyPair, Verdicts, Verification};
use crate::signature::{
    BETA, GAMMA1, H_OFFSET, OMEGA, SIGNATURE_BYTES, ground_c_tilde, hint_bytes, hints_of, sample_in_ball_bytes,
    set_z_field,
};

/// Random keys, each with a signature by every implementation.
pub const RANDOM_KEYS: usize = 32;
/// The valid signatures searched for the most hints and SampleInBall draws.
pub const VALID_SAMPLES: usize = 2048;
/// The c̃ values tried for the most SampleInBall draws.
pub const GRIND_TRIALS: u32 = 1 << 22;

/// The generated cases, by file.
pub struct Generated {
    pub random: Vec<Case>,
    pub malformed: Vec<Case>,
    pub adversarial: Vec<Case>,
    pub foreign_blob: Value,
    pub notes: Value,
}

/// Every generated case.
/// Error cases:
/// - an implementation fails to derive a key or sign
pub fn generate(book: &mut Book) -> anyhow::Result<Generated> {
    let pairs: Vec<KeyPair> = (0..RANDOM_KEYS)
        .map(|k| KeyPair::from_seed(bytes32(&format!("engine.e1.seed.{k}"))))
        .collect::<Result<_, _>>()?;
    let keys: Vec<usize> = pairs.iter().map(|p| book.key(&p.public_key)).collect();
    let mut random = Vec::new();
    for (k, pair) in pairs.iter().enumerate() {
        let engine = engine_message(&format!("engine.e1.digest.{k}"));
        let (message, context) =
            (stream(&format!("engine.e1.msg.{k}"), k * 37 % 200), stream(&format!("engine.e1.ctx.{k}"), k * 61 % 256));
        let libcrux_message = stream(&format!("engine.e1.libcrux.{k}"), 64);
        let signed = [
            ("AWS-LC, the engine's message", engine.clone(), vec![], pair.sign_aws_lc(&engine)?),
            ("RustCrypto, a context", message.clone(), context.clone(), pair.sign_rust_crypto(&message, &context)?),
            (
                "libcrux",
                libcrux_message.clone(),
                vec![],
                pair.sign_libcrux(&libcrux_message, &[], bytes32(&format!("engine.e1.rnd.{k}")))?,
            ),
        ];
        for (by, message, context, signature) in signed {
            random.push(Case { name: format!("random key {k}: {by}"), key: keys[k], message, context, signature });
        }
    }
    let (adversarial, notes) = adversarial(&pairs[0], keys[0])?;
    Ok(Generated {
        malformed: malformed(&pairs, &keys)?,
        foreign_blob: foreign_blob(book, &pairs, &keys),
        random,
        adversarial,
        notes,
    })
}

/// Malformed signatures, each made from a valid one by one change.
/// Error cases:
/// - an implementation fails to sign
fn malformed(pairs: &[KeyPair], keys: &[usize]) -> anyhow::Result<Vec<Case>> {
    // A base signature with room for one more hint and a polynomial holding at least two.
    let base = (0..)
        .map(|n| {
            let message = engine_message(&format!("engine.e1.base.{n}"));
            pairs[0].sign_rust_crypto(&message, &[]).map(|s| (message, s))
        })
        .find(|r| r.as_ref().map_or(true, |(_, s)| room_for_malleability(s)))
        .expect("an endless search")?;
    let (message, signature) = base;
    let hints = hints_of(&signature[H_OFFSET..]);
    let mut out = Vec::new();
    let mut push = |name: &str, key: usize, message: &[u8], context: &[u8], signature: Vec<u8>| {
        out.push(Case {
            name: format!("malformed: {name}"),
            key,
            message: message.to_vec(),
            context: context.to_vec(),
            signature,
        });
    };
    let with = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut s = signature.clone();
        f(&mut s);
        s
    };
    push("the base signature, unchanged", keys[0], &message, &[], signature.clone());
    for at in [0, 47, 48, 1648, 3247, 3248, 3302, 3303, 3308] {
        push(&format!("bit 0 of byte {at} flipped"), keys[0], &message, &[], with(&|s| s[at] ^= 1));
    }
    push("z = gamma1 - beta at coefficient 0", keys[0], &message, &[], with(&|s| set_z_field(s, 0, BETA)));
    push(
        "z = -(gamma1 - beta) at the last coefficient",
        keys[0],
        &message,
        &[],
        with(&|s| set_z_field(s, 1279, 2 * GAMMA1 - BETA)),
    );
    push("z field 0 (z = gamma1) at coefficient 0", keys[0], &message, &[], with(&|s| set_z_field(s, 0, 0)));
    let first = hints.iter().position(|p| !p.is_empty()).expect("a hinted polynomial");
    let pair = hints.iter().position(|p| p.len() >= 2).expect("a polynomial with two hints");
    let mut duplicated = hints.clone();
    duplicated[first].insert(0, hints[first][0]);
    push(
        "a hint index repeated (same hints)",
        keys[0],
        &message,
        &[],
        with(&|s| s[H_OFFSET..].copy_from_slice(&hint_bytes(&duplicated))),
    );
    let mut swapped = hints.clone();
    swapped[pair].swap(0, 1);
    push(
        "two hint indices swapped (same hints)",
        keys[0],
        &message,
        &[],
        with(&|s| s[H_OFFSET..].copy_from_slice(&hint_bytes(&swapped))),
    );
    push("a nonzero unused hint byte", keys[0], &message, &[], with(&|s| s[H_OFFSET + OMEGA - 1] = 1));
    push("a hint count above omega", keys[0], &message, &[], with(&|s| s[SIGNATURE_BYTES - 1] = 56));
    push(
        "hint counts decreasing",
        keys[0],
        &message,
        &[],
        with(&|s| s[H_OFFSET + OMEGA] = s[H_OFFSET + OMEGA + 1] + 1),
    );
    let mut moved = hints.clone();
    let last = moved[first].pop().expect("a hint");
    moved[first + 1].insert(0, last);
    push(
        "a hint moved to the next polynomial",
        keys[0],
        &message,
        &[],
        with(&|s| s[H_OFFSET..].copy_from_slice(&hint_bytes(&moved))),
    );
    push("truncated to 3,308 bytes", keys[0], &message, &[], signature[..SIGNATURE_BYTES - 1].to_vec());
    push("a byte appended", keys[0], &message, &[], [signature.as_slice(), &[0]].concat());
    push("empty", keys[0], &message, &[], vec![]);
    push("c~ zero", keys[0], &message, &[], with(&|s| s[..48].fill(0)));
    push("all zero", keys[0], &message, &[], vec![0; SIGNATURE_BYTES]);
    push("all 0xff", keys[0], &message, &[], vec![0xff; SIGNATURE_BYTES]);
    let mut flipped = message.clone();
    flipped[0] ^= 1;
    push("the message's first bit flipped", keys[0], &flipped, &[], signature.clone());
    push("under a one-byte context", keys[0], &message, &[0], signature.clone());
    push("under another key", keys[1], &message, &[], signature.clone());
    let other = pairs[0].sign_rust_crypto(&engine_message("engine.e1.other"), &[])?;
    push(
        "c~ of another signature by the key",
        keys[0],
        &message,
        &[],
        with(&|s| s[..48].copy_from_slice(&other[..48])),
    );
    Ok(out)
}

/// Whether `signature` has room for one more hint and a polynomial with at least two.
fn room_for_malleability(signature: &[u8]) -> bool {
    let hints = hints_of(&signature[H_OFFSET..]);
    let total: usize = hints.iter().map(Vec::len).sum();
    let first = hints.iter().position(|p| !p.is_empty());
    total < OMEGA && hints.iter().any(|p| p.len() >= 2) && first.is_some_and(|f| f < 5)
}

/// The inputs that cost the verifier most: a structurally valid signature with 55 hints and the c̃ found
/// to draw most in SampleInBall, and the valid signatures with the most hints and the most draws among
/// [`VALID_SAMPLES`] of the key's.
/// Error cases:
/// - RustCrypto fails to sign
fn adversarial(pair: &KeyPair, key: usize) -> anyhow::Result<(Vec<Case>, Value)> {
    let samples: Vec<(Vec<u8>, Vec<u8>)> = (0..VALID_SAMPLES)
        .map(|n| {
            let message = engine_message(&format!("engine.e1.sample.{n}"));
            pair.sign_rust_crypto(&message, &[]).map(|s| (message, s))
        })
        .collect::<Result<_, _>>()?;
    let hint_count = |s: &[u8]| usize::from(s[SIGNATURE_BYTES - 1]);
    let draws = |s: &[u8]| sample_in_ball_bytes(&s[..48]);
    let most_hints = samples.iter().max_by_key(|(_, s)| hint_count(s)).expect("samples");
    let most_draws = samples.iter().max_by_key(|(_, s)| draws(s)).expect("samples");
    let fewest_hints = samples.iter().min_by_key(|(_, s)| hint_count(s)).expect("samples");
    let (c_tilde, ground_draws) = ground_c_tilde("engine.e1.grind", GRIND_TRIALS);
    let full: [Vec<u8>; 6] =
        std::array::from_fn(|i| (0..if i == 5 { 10 } else { 9 }).map(|k| (k * 25 + i) as u8).collect());
    let mut crafted = most_hints.1.clone();
    crafted[..48].copy_from_slice(&c_tilde);
    crafted[H_OFFSET..].copy_from_slice(&hint_bytes(&full));
    let case = |name: String, (message, signature): &(Vec<u8>, Vec<u8>)| Case {
        name: format!("gas: {name}"),
        key,
        message: message.clone(),
        context: vec![],
        signature: signature.clone(),
    };
    let notes = json!({
        "validSamples": VALID_SAMPLES,
        "hintsPerValidSignature": { "min": hint_count(&fewest_hints.1), "max": hint_count(&most_hints.1) },
        "sampleInBallBytesPerValidSignature": { "max": draws(&most_draws.1) },
        "grindTrials": GRIND_TRIALS, "groundSampleInBallBytes": ground_draws,
    });
    let cases = vec![
        case(format!("valid, fewest hints ({})", hint_count(&fewest_hints.1)), fewest_hints),
        case(format!("valid, most hints ({})", hint_count(&most_hints.1)), most_hints),
        case(format!("valid, most SampleInBall bytes ({})", draws(&most_draws.1)), most_draws),
        case(
            format!("crafted, 55 hints and a ground c~ ({ground_draws} SampleInBall bytes)"),
            &(most_hints.0.clone(), crafted),
        ),
    ];
    Ok((cases, notes))
}

/// A signature by key 1 over μ computed with key 0's tr: it verifies under key 1's expanded A and t1
/// carrying key 0's tr, a blob that is no key's expansion, and under no key.
fn foreign_blob(book: &Book, pairs: &[KeyPair], keys: &[usize]) -> Value {
    let message = engine_message("engine.e1.foreign");
    let tr = shake256(&pairs[0].public_key, 64);
    let mu: [u8; 64] = shake256(&[tr.as_slice(), &[0, 0], &message].concat(), 64).try_into().expect("64 bytes");
    let signature = pairs[1].sign_mu(mu);
    let under = |at: usize| {
        let v = Verdicts::of(&Verification {
            public_key: book.public_key(keys[at]),
            message: &message,
            context: &[],
            signature: &signature,
        });
        json!({ "rustCrypto": v.rust_crypto, "awsLc": v.aws_lc, "libcrux": v.libcrux })
    };
    json!({ "victim": keys[0], "attacker": keys[1], "tr": hex0x(&tr), "msg": hex0x(&message), "sig": hex0x(&signature),
            "underVictim": under(0), "underAttacker": under(1) })
}

/// The engine's ML-DSA message over the digest derived from `label`.
fn engine_message(label: &str) -> Vec<u8> {
    engine_wire::pq_message(&bytes32(label)).to_vec()
}

/// `len` deterministic bytes for `label`.
fn stream(label: &str, len: usize) -> Vec<u8> {
    shake256(label.as_bytes(), len)
}

/// 32 deterministic bytes for `label`.
fn bytes32(label: &str) -> [u8; 32] {
    stream(label, 32).try_into().expect("32 bytes")
}
