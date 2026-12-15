//! The three Rust ML-DSA-65 implementations: AWS-LC, which signs in the enclave; RustCrypto's `ml-dsa`,
//! which every off-chain verifier runs; and libcrux, the formally verified oracle. Each derives keys,
//! signs and reaches a verdict here, so the on-chain verifier's vectors carry all three.

use aws_lc_rs::signature::{ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey};
use libcrux_ml_dsa::ml_dsa_65::{self as libcrux, MLDSA65Signature, MLDSA65VerificationKey};
use ml_dsa::{EncodedVerifyingKey, ExpandedSigningKey, MlDsa65, Seed, VerifyingKey};

/// A verdict the implementation cannot be asked for: AWS-LC verifies with an empty context only.
pub const NOT_ASKED: u8 = 2;

/// One implementation's verdict: 1 accepts, 0 refuses, [`NOT_ASKED`].
pub type Verdict = u8;

/// Each implementation's verdict on one verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdicts {
    pub rust_crypto: Verdict,
    pub aws_lc: Verdict,
    pub libcrux: Verdict,
}

/// One verification: a key, a message, a context and a signature, as bytes.
pub struct Verification<'a> {
    pub public_key: &'a [u8],
    pub message: &'a [u8],
    pub context: &'a [u8],
    pub signature: &'a [u8],
}

/// A key pair under all three implementations, from one FIPS 204 seed (ξ).
pub struct KeyPair {
    pub public_key: Vec<u8>,
    rust_crypto: ExpandedSigningKey<MlDsa65>,
    aws_lc: PqdsaKeyPair,
    libcrux: libcrux::MLDSA65KeyPair,
}

impl Verdicts {
    /// Each implementation's verdict on `v`.
    pub fn of(v: &Verification) -> Self {
        Self { rust_crypto: rust_crypto(v).into(), aws_lc: aws_lc(v), libcrux: libcrux_verdict(v).into() }
    }

    /// The verdict every implementation that was asked reaches, or `None` when they differ.
    pub fn consensus(&self) -> Option<bool> {
        let asked = [self.rust_crypto, self.aws_lc, self.libcrux].into_iter().filter(|v| *v != NOT_ASKED);
        let verdicts: Vec<u8> = asked.collect();
        verdicts.iter().all(|v| *v == verdicts[0]).then_some(verdicts[0] == 1)
    }
}

impl KeyPair {
    /// The key pair from `seed`, held to one public key across the three implementations.
    /// Error cases:
    /// - AWS-LC refuses the seed
    /// - the implementations derive different public keys
    pub fn from_seed(seed: [u8; 32]) -> anyhow::Result<Self> {
        let rust_crypto = ExpandedSigningKey::<MlDsa65>::from_seed(&Seed::from(seed));
        let aws_lc = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &seed)
            .map_err(|e| anyhow::anyhow!("AWS-LC refuses the seed: {e}"))?;
        let libcrux = libcrux::generate_key_pair(seed);
        let public_key = rust_crypto.verifying_key().encode().to_vec();
        anyhow::ensure!(
            aws_lc_rs::signature::KeyPair::public_key(&aws_lc).as_ref() == public_key.as_slice(),
            "AWS-LC derives another public key"
        );
        anyhow::ensure!(
            libcrux.verification_key.as_slice() == public_key.as_slice(),
            "libcrux derives another public key"
        );
        Ok(Self { public_key, rust_crypto, aws_lc, libcrux })
    }

    /// AWS-LC's hedged signature over `message` with an empty context, as the enclave signs.
    /// Error cases:
    /// - AWS-LC fails to sign
    pub fn sign_aws_lc(&self, message: &[u8]) -> anyhow::Result<Vec<u8>> {
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = self.aws_lc.sign(message, &mut signature).map_err(|e| anyhow::anyhow!("AWS-LC signing: {e}"))?;
        signature.truncate(len);
        Ok(signature)
    }

    /// RustCrypto's deterministic signature over `message` under `context`.
    /// Error cases:
    /// - the context is over 255 bytes
    pub fn sign_rust_crypto(&self, message: &[u8], context: &[u8]) -> anyhow::Result<Vec<u8>> {
        let signature = self
            .rust_crypto
            .sign_deterministic(message, context)
            .map_err(|e| anyhow::anyhow!("RustCrypto signing: {e}"))?;
        Ok(signature.encode().to_vec())
    }

    /// RustCrypto's deterministic signature over a precomputed μ (FIPS 204's external μ), so the caller
    /// chooses the `tr` μ binds.
    pub fn sign_mu(&self, mu: [u8; 64]) -> Vec<u8> {
        self.rust_crypto.sign_mu_deterministic(&mu.into()).encode().to_vec()
    }

    /// libcrux's signature over `message` under `context`, hedged with `randomness`.
    /// Error cases:
    /// - libcrux fails to sign
    pub fn sign_libcrux(&self, message: &[u8], context: &[u8], randomness: [u8; 32]) -> anyhow::Result<Vec<u8>> {
        let signature = libcrux::sign(&self.libcrux.signing_key, message, context, randomness)
            .map_err(|e| anyhow::anyhow!("libcrux signing: {e:?}"))?;
        Ok(signature.as_slice().to_vec())
    }
}

/// RustCrypto's verdict, reached as `engine_wire`'s ML-DSA check reaches it.
fn rust_crypto(v: &Verification) -> bool {
    let Ok(encoded) = EncodedVerifyingKey::<MlDsa65>::try_from(v.public_key) else { return false };
    let key = VerifyingKey::<MlDsa65>::decode(&encoded);
    ml_dsa::Signature::<MlDsa65>::try_from(v.signature)
        .is_ok_and(|signature| key.verify_with_context(v.message, v.context, &signature))
}

/// AWS-LC's verdict, which it gives only for an empty context.
fn aws_lc(v: &Verification) -> Verdict {
    if !v.context.is_empty() {
        return NOT_ASKED;
    }
    UnparsedPublicKey::new(&ML_DSA_65, v.public_key).verify(v.message, v.signature).is_ok().into()
}

/// libcrux's verdict.
fn libcrux_verdict(v: &Verification) -> bool {
    let key = <[u8; 1952]>::try_from(v.public_key);
    let signature = <[u8; 3309]>::try_from(v.signature);
    let (Ok(key), Ok(signature)) = (key, signature) else { return false };
    let (key, signature) = (MLDSA65VerificationKey::new(key), MLDSA65Signature::new(signature));
    libcrux::verify(&key, v.message, v.context, &signature).is_ok()
}
