//! A tool from before X-Wing reads an enclave's offer in its own schema, which refuses the `kem` field, so it stops
//! before it encrypts anything; the tool with X-Wing refuses an enclave from before it, naming both formats
//! (`admin::secrets`).

use serde::Deserialize;

use super::*;

/// The offer the release before X-Wing's `engine admin deliver-secrets` reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields hold the schema the tool parses")]
struct EarlierOffer {
    public_key: String,
    config_sha256: String,
    status: serde_json::Value,
    evidence: serde_json::Value,
}

#[tokio::test]
async fn a_tool_from_before_x_wing_cannot_read_an_enclaves_offer() {
    let enclave = Enclave::start("secrets-kem-offer").await;
    let mut stream = TcpStream::connect(&enclave.address).await.unwrap();
    send(&mut stream, &Hello { nonce: hex::encode([0x5c; 32]) }).await.unwrap();
    let offer: serde_json::Value = receive(&mut stream).await.unwrap();
    assert_eq!(offer["kem"], crate::handover::KEM_ID);
    let unread = serde_json::from_value::<EarlierOffer>(offer).unwrap_err().to_string();
    assert!(unread.contains("unknown field `kem`"), "{unread}");
}
