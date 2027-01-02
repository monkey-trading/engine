//! A stream connection's wrapping: the first wrapped op hands its sealer to the sink, which wraps every text frame
//! from then on; later ops open in order; and what the connection does not accept closes it with its reason.

use engine_wire::wrap::{ClientEnd, seeded_rng, wrap};
use futures_util::SinkExt;

use super::*;
use crate::tee::EnclaveKey;
use crate::test_support::signing;

const OP: &str = r#"{"op":"quotes","account":"0x0707070707070707070707070707070707070707","markets":[1]}"#;
/// The longest op an opening accepts in these tests.
const MAX_OP_BYTES: usize = 1024;

#[tokio::test]
async fn a_wrapped_op_opens_and_every_frame_after_it_goes_out_wrapped() {
    let (mut opening, sealer) = opening(false);
    let mut sink = WrappingSink::new(Vec::<Message>::new(), sealer);
    // Before the client wraps anything, the public log's frames go out as they are.
    sink.send(Message::Text("before".into())).await.unwrap();
    let (first, mut client) = client_message(OP);
    assert_eq!(opening.receive(Message::Binary(first.into())), Ok(Some(OP.to_owned())));
    sink.send(Message::Text("quote".into())).await.unwrap();
    sink.send(Message::Text("heartbeat".into())).await.unwrap();
    // A close frame is a WebSocket control frame, and goes out as it is.
    sink.send(Message::Close(None)).await.unwrap();
    let sent = std::mem::take(&mut sink.inner);
    assert_eq!(sent[0], Message::Text("before".into()));
    for (message, text) in sent[1..3].iter().zip(["quote", "heartbeat"]) {
        let Message::Binary(bytes) = message else { panic!("frame {text} went out in the clear: {message:?}") };
        assert_eq!(client.unwrap(bytes).unwrap(), text.as_bytes());
    }
    assert_eq!(sent[3], Message::Close(None));
}

#[tokio::test]
async fn a_later_op_opens_in_order_and_one_out_of_order_closes_the_connection() {
    let (mut opening, _sealer) = opening(false);
    let (first, mut client) = client_message(OP);
    opening.receive(Message::Binary(first.into())).unwrap();
    let (second, third) = (client.wrap_next(b"second").unwrap(), client.wrap_next(b"third").unwrap());
    assert_eq!(opening.receive(Message::Binary(second.into())), Ok(Some("second".into())));
    let (fourth, fifth) = (client.wrap_next(b"fourth").unwrap(), client.wrap_next(b"fifth").unwrap());
    drop((third, fourth));
    assert_eq!(opening.receive(Message::Binary(fifth.into())), Err(DOES_NOT_OPEN));
}

#[tokio::test]
async fn text_after_a_wrapped_op_or_a_message_that_does_not_open_closes_the_connection() {
    let (mut opening, _sealer) = opening(false);
    assert_eq!(opening.receive(Message::Binary(b"junk".to_vec().into())), Err(DOES_NOT_OPEN));
    let (first, _) = client_message(OP);
    opening.receive(Message::Binary(first.into())).unwrap();
    assert_eq!(opening.receive(Message::Text(OP.into())), Err(TEXT_AFTER_WRAPPED));
    // A ping carries no op.
    assert_eq!(opening.receive(Message::Ping(Vec::new().into())), Ok(None));
}

#[tokio::test]
async fn an_unwrapped_op_is_taken_unless_wrapping_is_required() {
    let (mut taking, _) = opening(false);
    assert_eq!(taking.receive(Message::Text(OP.into())), Ok(Some(OP.to_owned())));
    let (mut requiring, _) = opening(true);
    assert_eq!(requiring.receive(Message::Text(OP.into())), Err(UNWRAPPED_REFUSED));
    let (first, _) = client_message(OP);
    assert_eq!(requiring.receive(Message::Binary(first.into())), Ok(Some(OP.to_owned())));
}

#[tokio::test]
async fn an_op_longer_than_the_body_limit_closes_the_connection_wrapped_or_not() {
    let long = format!("{:width$}", OP, width = MAX_OP_BYTES + 1);
    let at_limit = format!("{:width$}", OP, width = MAX_OP_BYTES);
    let (mut clear, _) = opening(false);
    assert_eq!(clear.receive(Message::Text(long.clone().into())), Err(TOO_LONG));
    let (mut clear, _) = opening(false);
    assert_eq!(clear.receive(Message::Text(at_limit.clone().into())), Ok(Some(at_limit.clone())));
    let (mut wrapped, _) = opening(false);
    let (first, _) = client_message(&long);
    assert_eq!(wrapped.receive(Message::Binary(first.into())), Err(TOO_LONG));
    let (mut wrapped, _) = opening(false);
    let (first, _) = client_message(&at_limit);
    assert_eq!(wrapped.receive(Message::Binary(first.into())), Ok(Some(at_limit)));
}

#[tokio::test]
async fn a_wrapped_message_that_holds_no_text_closes_the_connection() {
    let (mut opening, _) = opening(false);
    let (first, _) = client_message_bytes(&[0xff, 0xfe]);
    assert_eq!(opening.receive(Message::Binary(first.into())), Err(NOT_TEXT));
}

// ── Helpers ──

/// Returns an opening under the published mock enclave's key, rejecting unwrapped ops when `require_wrapped`, and where
/// its sealer goes.
fn opening(require_wrapped: bool) -> (Opening, oneshot::Receiver<EnclaveSealer>) {
    let (handoff, sealer) = oneshot::channel();
    (Opening::new(signing(), (require_wrapped, MAX_OP_BYTES), handoff), sealer)
}

/// Returns `op` wrapped as a client's first stream message to the published mock enclave's encryption key.
fn client_message(op: &str) -> (Vec<u8>, ClientEnd) {
    client_message_bytes(op.as_bytes())
}

/// Returns `bytes` wrapped as a client's first stream message to the published mock enclave's encryption key.
fn client_message_bytes(bytes: &[u8]) -> (Vec<u8>, ClientEnd) {
    let key = EnclaveKey::test_key();
    wrap(key.decryption_key().encryption_key(), Exchange::Stream, bytes, &mut seeded_rng([3; 32])).unwrap()
}
