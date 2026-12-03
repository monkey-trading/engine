//! The multi-leg order's EIP-712 vectors in `fixtures/eip712.json`: the engine reproduces each signature, made by
//! Foundry's `cast wallet sign --data` over the published typed data, from the request body, and the typed data's
//! message is the body's legs in order.

use alloy_dyn_abi::TypedData;
use alloy_primitives::hex;
use engine_core::command::MultiOrderRequest;
use engine_core::eip712::{self, Signature, multi_order_hash};
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde::Deserialize;
use serde_json::{Value, json};

const VECTORS: &str = include_str!("fixtures/eip712.json");

#[derive(Deserialize)]
struct Vectors {
    private_key: String,
    chain_id: u64,
    vault: AccountId,
    requests: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    kind: String,
    nonce: u64,
    expires_at: Millis,
    body: Value,
    typed_data: Value,
    signature: Signature,
}

#[test]
fn the_engine_reproduces_each_multi_leg_vector_signature_from_its_request_body() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    let key = SigningKey::from_slice(&hex::decode(&vectors.private_key).unwrap()).unwrap();
    let domain = eip712::domain(vectors.chain_id, vectors.vault);
    let mut checked = 0;
    for vector in vectors.requests.iter().filter(|vector| vector.kind == "multi_order") {
        let (nonce, expires_at) = (vector.nonce, vector.expires_at);
        let req: MultiOrderRequest = serde_json::from_value(vector.body.clone()).unwrap();
        let legs: Vec<Value> = req
            .legs
            .iter()
            .map(|leg| {
                json!({
                    "market": leg.market, "side": leg.side, "qty": leg.qty.raw().to_string(),
                    "quoted": leg.quoted.raw().to_string(),
                })
            })
            .collect();
        let message = json!({
            "account": req.account.to_string(), "nonce": nonce, "expiresAt": expires_at,
            "legs": legs, "reduceOnly": req.reduce_only, "hasMaxSlippage": req.max_slippage_bps.is_some(),
            "maxSlippageBps": req.max_slippage_bps.unwrap_or(0),
        });
        let hash = multi_order_hash(&domain, &req, nonce, expires_at);
        assert_eq!(vector.typed_data["message"], message, "the typed data's message is the body's");
        let typed: TypedData = serde_json::from_value(vector.typed_data.clone()).unwrap();
        assert_eq!(typed.eip712_signing_hash().unwrap(), hash, "a wallet and the engine hash it alike");
        assert_eq!(eip712::sign(&key, &hash), vector.signature, "the engine reproduces the signature");
        checked += 1;
    }
    assert_eq!(checked, 2, "the vectors name a growing and a reduce-only order");
}
