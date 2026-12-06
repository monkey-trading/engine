//! The keys and verification cases the vectors hold, each case with the three Rust implementations'
//! verdicts, and the JSON the Foundry test reads.

use serde_json::{Value, json};

use crate::blob;
use crate::isolated::hex0x;
use crate::rust_impls::{Verdicts, Verification};

/// One verification the vectors hold, before the Rust implementations are asked.
pub struct Case {
    pub name: String,
    pub key: usize,
    pub message: Vec<u8>,
    pub context: Vec<u8>,
    pub signature: Vec<u8>,
}

/// The distinct public keys the cases verify under, and every case where the Rust implementations
/// disagree.
#[derive(Default)]
pub struct Book {
    keys: Vec<Vec<u8>>,
    pub disagreements: Vec<(String, Verdicts)>,
}

impl Book {
    /// The index of `public_key`, added if it is new.
    pub fn key(&mut self, public_key: &[u8]) -> usize {
        if let Some(at) = self.keys.iter().position(|k| k == public_key) {
            return at;
        }
        self.keys.push(public_key.to_vec());
        self.keys.len() - 1
    }

    /// The bytes of key `at`.
    pub fn public_key(&self, at: usize) -> &[u8] {
        &self.keys[at]
    }

    /// The keys as the Foundry test reads them: each key, whether it is the 1,952 bytes the on-chain
    /// expansion takes, and the code hashes of its two blob halves.
    pub fn keys_json(&self) -> Value {
        let keys: Vec<Value> = self
            .keys
            .iter()
            .map(|key| match <&[u8; 1952]>::try_from(key.as_slice()) {
                Ok(full) => {
                    let [h0, h1] = blob::halves(full);
                    json!({ "pk": hex0x(key), "expandable": true,
                            "codeHash0": hex0x(&blob::code_hash(&h0)), "codeHash1": hex0x(&blob::code_hash(&h1)) })
                }
                Err(_) => json!({ "pk": hex0x(key), "expandable": false,
                                  "codeHash0": hex0x(&[0; 32]), "codeHash1": hex0x(&[0; 32]) }),
            })
            .collect();
        json!({ "count": keys.len(), "keys": keys })
    }

    /// `cases` with each implementation's verdict and the expected one, the verdict all that were asked
    /// reach; where they differ, RustCrypto's, the engine's verifier, with the case recorded.
    pub fn cases_json(&mut self, cases: &[Case]) -> Value {
        let cases: Vec<Value> = cases
            .iter()
            .map(|case| {
                let verdicts = Verdicts::of(&Verification {
                    public_key: &self.keys[case.key],
                    message: &case.message,
                    context: &case.context,
                    signature: &case.signature,
                });
                let consensus = verdicts.consensus();
                if consensus.is_none() {
                    self.disagreements.push((case.name.clone(), verdicts));
                }
                json!({
                    "name": case.name, "key": case.key, "msg": hex0x(&case.message), "ctx": hex0x(&case.context),
                    "sig": hex0x(&case.signature), "rustCrypto": verdicts.rust_crypto, "awsLc": verdicts.aws_lc,
                    "libcrux": verdicts.libcrux, "agree": consensus.is_some(),
                    "expected": consensus.unwrap_or(verdicts.rust_crypto == 1),
                })
            })
            .collect();
        json!({ "count": cases.len(), "cases": cases })
    }
}
