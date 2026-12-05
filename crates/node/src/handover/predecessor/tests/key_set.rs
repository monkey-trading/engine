//! The key-set format between releases. A successor from before the hybrid identity cannot read a holder's challenge,
//! which names format 2, whose keys carry an ML-DSA-65 seed. A holder refuses a request for the keys that names
//! another format, or none, before its stop.

use serde::Deserialize;

use super::*;

use crate::handover::KEY_SET_FORMAT;

/// The challenge a release with X-Wing and from before the hybrid identity reads: every field it knows, and no other.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "the fields hold the schema that release parses")]
struct XWingChallenge {
    nonce: String,
    #[serde(default)]
    standby: bool,
    #[serde(default)]
    kem: Option<u16>,
}

/// Such a successor reads the challenge in its own schema, which refuses the `key_set` field, so it stops before it
/// sends anything.
#[tokio::test]
async fn a_successor_from_before_the_hybrid_identity_cannot_read_a_holders_challenge() {
    let exchange = Exchange::start("handover-key-set-challenge").await;
    let mut stream = TcpStream::connect(&exchange.address).await.unwrap();
    let challenge: serde_json::Value = receive(&mut stream).await.unwrap();
    assert_eq!(challenge["key_set"], KEY_SET_FORMAT);
    let unread = serde_json::from_value::<XWingChallenge>(challenge).unwrap_err().to_string();
    assert!(unread.contains("unknown field `key_set`"), "{unread}");
}

/// A request for the keys naming no format, as only a connection altered after the challenge carries, or another
/// format, is refused before the stop.
#[tokio::test]
async fn a_holder_refuses_a_request_for_the_keys_naming_no_key_set_or_another_before_it_stops() {
    let mut exchange = Exchange::start("handover-key-set-holder").await;
    exchange.make_upgrade_current();
    let config = exchange.successor.file_sha256;
    for (key_set, said) in [(None, "names no key-set format"), (Some(1), "reads key-set format 1")] {
        let (mut stream, _, request) = exchange.connect(config).await;
        send(&mut stream, &Request { key_set, ..request }).await.unwrap();
        let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
        let Reply::Refused { reason } = reply else { panic!("{said}: the holder answered with more than a refusal") };
        assert!(reason.contains(said), "{said}: {reason}");
    }
    assert!(exchange.drains.try_recv().is_err(), "sequencing stopped");
    assert!(!exchange.run.is_finished(), "the holder stopped serving");
}
