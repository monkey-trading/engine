//! A follower takes a frame of the largest legal message, double escaped, and refuses one byte more; the server writes
//! such a frame whatever limits it sets on what it reads.

use axum::Router;
use axum::extract::ws::{Message as ServerMessage, WebSocketUpgrade};
use axum::routing::get;
use futures_util::StreamExt;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::error::CapacityError;

use super::*;

/// A server on a loopback port that sends one text frame of `length` bytes to whoever connects, with the limits the
/// real stream route sets on what it reads (`api/stream`: `max_body_bytes`, 64 KiB in the release configurations).
async fn serving(length: usize) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().route(
        "/",
        get(move |ws: WebSocketUpgrade| async move {
            ws.max_message_size(64 * 1024).max_frame_size(64 * 1024).on_upgrade(move |mut socket| async move {
                // A frame of quotes, the worst a double-escaped message takes.
                let _ = socket.send(ServerMessage::Text("\"".repeat(length).into())).await;
                let _ = socket.recv().await;
            })
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, task)
}

/// What a follower's socket reads from a server sending a frame of `length` bytes.
async fn received(length: usize) -> Result<usize, Error> {
    let (url, task) = serving(length).await;
    let (mut socket, _) = connect_async_with_config(url.as_str(), Some(stream_config()), false).await.unwrap();
    let read = socket.next().await.expect("a frame or its refusal");
    task.abort();
    read.map(|message| message.into_text().map(|text| text.len()).unwrap_or(0))
}

#[test]
fn the_limit_holds_a_message_at_the_cap_escaped_twice() {
    // A command at its cap and its events fit a message, and a frame holds a message escaped twice.
    const { assert!(MAX_MESSAGE_JSON_BYTES >= 2 * MAX_COMMAND_BYTES) };
    const { assert!(MAX_STREAM_FRAME_BYTES >= 2 * MAX_MESSAGE_JSON_BYTES + FRAME_ENVELOPE_BYTES) };
    // Tungstenite's defaults, which the stream was opened with before, were below the worst frame.
    let default = WebSocketConfig::default();
    assert!(default.max_frame_size.unwrap() < 2 * MAX_COMMAND_BYTES + FRAME_ENVELOPE_BYTES);
    let config = stream_config();
    assert_eq!(
        (config.max_frame_size, config.max_message_size),
        (Some(MAX_STREAM_FRAME_BYTES), Some(MAX_STREAM_FRAME_BYTES))
    );
}

#[tokio::test]
async fn a_frame_of_exactly_the_limit_is_taken_and_the_server_writes_it_whatever_its_own_limits() {
    let length = MAX_STREAM_FRAME_BYTES;
    assert_eq!(received(length).await.unwrap(), length);
}

#[tokio::test]
async fn a_frame_one_byte_over_the_limit_is_refused() {
    let refused = received(MAX_STREAM_FRAME_BYTES + 1).await.unwrap_err();
    assert!(matches!(refused, Error::Capacity(CapacityError::MessageTooLong { .. })), "{refused:?}");
}

#[test]
fn the_follower_opens_its_stream_with_these_limits_and_no_other_connection_takes_the_defaults() {
    let follow = include_str!("../follow.rs");
    assert!(follow.contains("Some(super::frame_limits::stream_config())"), "the stream is opened with the limits");
    assert!(!follow.contains("connect_async_tls_with_config(url.as_str(), None"), "no connection takes the defaults");
}
