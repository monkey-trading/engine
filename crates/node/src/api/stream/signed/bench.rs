//! What one large log entry costs to put on every signed subscriber's stream: the daily rollover's
//! entry is about 48 MB of events at #905's launch book. "Per subscriber" encodes, hashes and escapes
//! it for each connection, as the stream did before; "shared" does that once and frames it per
//! connection. And what a second of signed frames costs at 256 connections, the production template's
//! `api.max_subscribers`, at message rates from quiet to a backfill's, its ML-DSA chain points placed by
//! the stream's own framing, a heartbeat's included. Run it in a quiet CPU window:
//! `cargo test -p engine-node --lib api::stream::signed::bench -- --ignored --nocapture --test-threads=1`.

use super::*;
use std::hint::black_box;
use std::time::Instant;

use engine_wire::Connection;
use tokio::sync::watch;

use crate::log::Manifest;
use crate::log::Offset;
use crate::sequencer::{StreamBody, StreamMsg};
use crate::test_support::{TestSequencer, deposit, log_messages, scratch_dir, signing};

const TARGET_BYTES: usize = 48 << 20;

/// A command entry whose events repeat the first logged command's until its JSON is `TARGET_BYTES`.
async fn rollover_sized() -> StreamMsg {
    let dir = scratch_dir("stream-frame-bench");
    let node = TestSequencer::start_legacy(&dir, 64);
    node.submit(deposit(1, "dep")).await;
    let message = log_messages(&dir, Offset::start_of(0)).into_iter().find(|m| m.contains(r#""events":[{"#)).unwrap();
    let StreamMsg { offset, body: StreamBody::Command(mut entry), .. } = serde_json::from_str(&message).unwrap() else {
        unreachable!("the first message with events is a command")
    };
    let events = entry.events.take().unwrap();
    let one = serde_json::to_string(&events).unwrap().len();
    entry.events = Some(events.iter().cloned().cycle().take(events.len() * (TARGET_BYTES / one + 1)).collect());
    StreamMsg::from_body(offset, StreamBody::Command(entry))
}

fn framing() -> Framing {
    let (_, manifest) = watch::channel(Manifest::default());
    Framing::new(signing(), Connection::new([7; 32], "/v1/stream?signed=1"), manifest, false)
}

#[tokio::test]
#[ignore = "benchmark: run in a quiet CPU window"]
async fn rollover_frame_cost() {
    let msg = rollover_sized().await;
    for subscribers in [1usize, 256] {
        let mut framings: Vec<Framing> = (0..subscribers).map(|_| framing()).collect();
        let began = Instant::now();
        let mut bytes = 0;
        for framing in &mut framings {
            let json = serde_json::to_string(&msg).unwrap();
            bytes = framing.frame(json).unwrap().frame.len();
            black_box(&bytes);
        }
        let per_subscriber = began.elapsed();

        let mut framings: Vec<Framing> = (0..subscribers).map(|_| framing()).collect();
        let shared_msg = StreamMsg::from_body(msg.offset, msg.body.clone());
        let began = Instant::now();
        for framing in &mut framings {
            let framed = shared_msg.framed().unwrap();
            black_box(framing.frame_parts(&framed.sha256, &framed.escaped).unwrap());
        }
        let shared = began.elapsed();
        println!(
            "FRAME rollover subscribers={subscribers} json_bytes={} frame_bytes={bytes} per_subscriber_ms={} shared_ms={}",
            shared_msg.json().unwrap().len(),
            per_subscriber.as_millis(),
            shared.as_millis()
        );
    }
}

#[tokio::test(start_paused = true)]
#[ignore = "benchmark: run in a quiet CPU window"]
async fn chain_point_cost_at_256_connections() {
    const CONNECTIONS: usize = 256;
    let msg = serde_json::to_string(&small_command()).unwrap();
    for rate in [1u32, 10, 128, 1_280] {
        let mut framings: Vec<Framing> = (0..CONNECTIONS).map(|_| framing()).collect();
        let (mut points, mut busy) = (0usize, std::time::Duration::ZERO);
        // One second of the stream: `rate` messages on every connection, then each one's heartbeat, a
        // second apart at the shortest interval a server runs.
        for _ in 0..rate {
            tokio::time::advance(std::time::Duration::from_secs(1) / rate).await;
            let began = Instant::now();
            for framing in &mut framings {
                points += usize::from(black_box(framing.frame(msg.clone()).unwrap().frame).contains(r#","pq":"#));
            }
            busy += began.elapsed();
        }
        let began = Instant::now();
        for framing in &mut framings {
            let heartbeat = framing.point(r#"{"type":"heartbeat","head":null}"#).unwrap();
            points += usize::from(black_box(heartbeat).contains(r#","pq":"#));
        }
        busy += began.elapsed();
        println!(
            "POINTS connections={CONNECTIONS} messages_per_s={rate} points_per_connection={:.1} cpu_ms_per_s={}",
            points as f64 / CONNECTIONS as f64,
            busy.as_millis()
        );
    }
}

/// A command message of a few hundred bytes, as a quiet stream carries.
fn small_command() -> serde_json::Value {
    serde_json::json!({ "offset": "7:0", "type": "command", "seq": 7, "ts": 1_794_841_200_123u64,
        "cmd": { "type": "tick" }, "events": [] })
}
