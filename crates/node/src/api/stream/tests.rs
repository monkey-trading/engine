//! The stream's subscribers.

use super::*;
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use engine_core::command::{Command, Sequenced};
use engine_core::types::AccountId;
use engine_wire::{FrameVerifier, MAX_HEARTBEAT_INTERVAL_MS, PQ_POINT_BYTES, SignedFrame};
use tokio::time::{Instant, timeout};

use crate::api::Signing;
use crate::clock::test_clock::TestClock;
use crate::log::{CommandEntry, LogEntry};
use crate::tee::EnclaveKey;
use crate::test_support::trusted;

const SEND_TIMEOUT: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn a_subscriber_that_stops_reading_is_closed_at_the_send_timeout() {
    let (live, feed) = live_feed(4);
    live.send(tick(0)).unwrap();
    let mut subscriber = Subscriber { stopped_reading: true, ..Subscriber::default() };
    let started = tokio::time::Instant::now();
    timeout(Duration::from_secs(60), forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)))
        .await
        .expect("closed, not waited on");
    assert_eq!(started.elapsed(), SEND_TIMEOUT);
    assert!(subscriber.sent.is_empty());
    drop(live);
}

#[tokio::test(start_paused = true)]
async fn a_live_message_is_timed_from_its_stamp_once_sent_to_the_subscriber() {
    let stamped = |seq| Arc::new(Arc::into_inner(tick(seq)).unwrap().stamped_at(std::time::Instant::now()));
    // A message read back from the log carries no stamp, and one never sent is not timed.
    for (stopped_reading, timed) in [(false, 2), (true, 0)] {
        let (live, feed) = live_feed(4);
        let sent = Histogram::new(crate::metrics::LATENCY_BUCKETS);
        let feed = feed.timed(sent.clone());
        for msg in [stamped(0), tick(1), stamped(2)] {
            live.send(msg).unwrap();
        }
        let mut subscriber = Subscriber { stopped_reading, ..Subscriber::default() };
        let _ = timeout(
            Duration::from_secs(60),
            forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)),
        )
        .await;
        assert_eq!(subscriber.sent.len(), if stopped_reading { 0 } else { 3 });
        assert_eq!(crate::metrics::latency::observed(&sent).0, timed, "stopped reading: {stopped_reading}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_subscriber_that_disconnects_is_dropped_with_no_message_sent() {
    let (_live, feed) = live_feed(4);
    let mut subscriber = Subscriber { disconnected: true, ..Subscriber::default() };
    timeout(Duration::from_secs(60), forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)))
        .await
        .expect("its place is freed without waiting for a message");
    assert!(subscriber.sent.is_empty());
    assert!(!subscriber.closed, "nothing is left to answer");
}

#[tokio::test(start_paused = true)]
async fn a_subscriber_close_is_answered() {
    let (_live, feed) = live_feed(4);
    let incoming = VecDeque::from([Ok(Message::Ping(vec![1].into())), Ok(Message::Close(None))]);
    let mut subscriber = Subscriber { incoming, ..Subscriber::default() };
    timeout(Duration::from_secs(60), forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)))
        .await
        .expect("the stream ends at the subscriber's close");
    assert!(subscriber.closed, "the close reply is flushed");
}

#[tokio::test(start_paused = true)]
async fn what_a_subscriber_sends_does_not_end_its_stream() {
    let (live, feed) = live_feed(4);
    let incoming = VecDeque::from([Ok(Message::Text("hello".into())), Ok(Message::Pong(vec![].into()))]);
    let mut subscriber = Subscriber { incoming, ..Subscriber::default() };
    let open = timeout(
        Duration::from_secs(60),
        forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)),
    )
    .await;
    assert!(open.is_err(), "the stream is still open");
    assert!(subscriber.incoming.is_empty(), "what it sent was read");
    drop(live);
}

#[tokio::test(start_paused = true)]
async fn a_subscriber_read_error_ends_its_stream() {
    let (_live, feed) = live_feed(4);
    let incoming = VecDeque::from([Err(Error::new(io::Error::other("connection reset")))]);
    let mut subscriber = Subscriber { incoming, ..Subscriber::default() };
    timeout(Duration::from_secs(60), forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)))
        .await
        .expect("the stream ends at the read error");
    assert!(!subscriber.closed);
}

#[tokio::test(start_paused = true)]
async fn every_arm_stays_live_while_another_is_busy() {
    // Input that keeps coming still lets a message published mid-flood go out before the flood ends.
    let (live, feed) = live_feed(4);
    let incoming = (0..10_000).map(|_| Ok(Message::Text("noise".into()))).collect();
    let mut subscriber = Subscriber { incoming, publish_after: Some((100, live.clone())), ..Subscriber::default() };
    let _open = timeout(
        Duration::from_secs(60),
        forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)),
    )
    .await;
    let left = subscriber.input_left_at_first_send.expect("the message mid-flood was sent");
    assert!(left > 0, "sending stays live under a flood of input");

    // A backlog of messages still lets input be read, and a close be answered, before it drains.
    for (input, answered) in [(Message::Ping(vec![1].into()), false), (Message::Close(None), true)] {
        let (live, feed) = live_feed(1024);
        for seq in 0..500 {
            live.send(tick(seq)).unwrap();
        }
        let mut subscriber = Subscriber { incoming: VecDeque::from([Ok(input.clone())]), ..Subscriber::default() };
        let _ = timeout(
            Duration::from_secs(60),
            forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)),
        )
        .await;
        let sent = subscriber.sent_when_first_read.expect("the input was read");
        assert!(sent < 500, "{input:?} read while {} messages still waited", 500 - sent);
        assert_eq!(subscriber.closed, answered, "{input:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_quiet_signed_subscriber_gets_a_heartbeat_at_once_and_then_exactly_each_interval() {
    let (live, feed) = live_feed(4);
    let interval = Duration::from_secs(5);
    let time = trusted(Arc::new(TestClock::default()));
    let signing = Signing::new(Arc::new(EnclaveKey::test_key()), 31337, AccountId([0; 20]), interval, time);
    let connection = Connection::new([7; 32], "/v1/stream?signed=1&challenge=07");
    let framing = Framing::new(Arc::new(signing), connection, watch::channel(Manifest::default()).1, false);
    let mut subscriber = Subscriber::default();
    let started = Instant::now();
    let _open = timeout(
        interval * 3 + Duration::from_millis(1),
        forward(&mut subscriber, feed, SEND_TIMEOUT, (Some(framing), None), (None, None, None)),
    )
    .await;
    let offsets: Vec<Duration> = subscriber.sent_at.iter().map(|at| at.duration_since(started)).collect();
    assert_eq!(offsets, [Duration::ZERO, interval, interval * 2, interval * 3]);
    let deployment = engine_wire::Deployment { chain_id: 31337, vault: [0; 20] };
    let mut verifier =
        FrameVerifier::new(EnclaveKey::test_key().signer(), deployment, connection, MAX_HEARTBEAT_INTERVAL_MS);
    for sent in &subscriber.sent {
        let Message::Text(text) = sent else { panic!("{sent:?}") };
        let frame: SignedFrame = serde_json::from_str(text).unwrap();
        assert_eq!(verifier.verify(&frame, 0), Ok(()));
        assert_eq!(frame.msg, r#"{"type":"heartbeat","head":null}"#);
    }
    drop(live);
}

/// A server that ends a signed connection itself, as when it stops, when the log on disk does not hold
/// what the channel skipped, or when a message does not encode, sends a signed `close` frame naming
/// why, a chain point that confirms every frame before it.
#[tokio::test(start_paused = true)]
async fn a_server_that_ends_a_signed_connection_sends_a_signed_close() {
    for (why, sent, reason) in [
        ("stopped", vec![tick(0)], "the server stopped"),
        ("a gap", vec![tick(0), tick(5)], "the server could not read the log"),
        (
            "an unencodable message",
            vec![tick(0), Arc::new(StreamMsg::unencodable(Offset::start_of(1)))],
            "the server could not encode a message",
        ),
    ] {
        let (live, feed) = live_feed(4);
        sent.into_iter().for_each(|msg| _ = live.send(msg).unwrap());
        // The sequencer stops once the subscriber has the messages.
        drop(live);
        let (frames, verifier) = signed_forward(feed, None).await;
        let close = frames.last().expect("frames");
        assert_eq!(close.msg, format!(r#"{{"type":"close","reason":"{reason}"}}"#), "{why}");
        assert!(close.pq.is_some() && frames.iter().any(|frame| frame.msg.contains(r#""type":"command""#)), "{why}");
        assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(close.n), None), "{why}");
    }
}

/// A message of `PQ_POINT_BYTES` or more goes to the socket after a bare point over the frames before it,
/// which no point covered yet, and is a point itself: no frame waits behind its transfer.
#[tokio::test]
async fn a_long_message_reaches_the_socket_after_a_bare_point_over_the_frames_before_it() {
    let mut framing = framing();
    let (mut sent, mut verifier) = (Vec::new(), verifier());
    for msg in ["{}", "{}"] {
        assert!(send_framed(&mut sent, framing.frame(msg.into()).unwrap(), SEND_TIMEOUT, None).await);
    }
    let long = format!(r#"{{"pad":"{}"}}"#, "a".repeat(PQ_POINT_BYTES));
    assert!(send_framed(&mut sent, framing.frame(long).unwrap(), SEND_TIMEOUT, None).await);
    let texts: Vec<&str> = sent.iter().map(|message| message.to_text().unwrap()).collect();
    let [first, second, point, long] = texts.as_slice() else { panic!("{} messages", texts.len()) };
    assert!(
        verifier.verify_text(first, 0).unwrap().pq.is_some() && verifier.verify_text(second, 0).unwrap().pq.is_none()
    );
    assert_eq!(verifier.confirm_text(point, 0).unwrap().n, 1, "a bare point over the frame before");
    assert!(verifier.verify_text(long, 0).unwrap().pq.is_some());

    // Through `forward`, however the first heartbeat falls among them, no frame is unconfirmed as the long
    // message's frame starts.
    let (live, feed) = live_feed(4);
    [tick(0), tick(1), long_tick(2)].into_iter().for_each(|msg| _ = live.send(msg).unwrap());
    drop(live);
    let (texts, mut verifier) = (forwarded(feed).await, self::verifier());
    let mut reached = false;
    for text in texts.iter().filter_map(|message| message.to_text().ok()) {
        if serde_json::from_str::<engine_wire::BarePoint>(text).is_ok() {
            verifier.confirm_text(text, 0).unwrap();
            continue;
        }
        if text.len() >= PQ_POINT_BYTES {
            assert_eq!(verifier.unconfirmed(), None, "the frames before the long one are confirmed first");
            reached = true;
        }
        verifier.verify_text(text, 0).unwrap();
    }
    assert!(reached && verifier.unconfirmed().is_none());
}

/// `forward`'s signed frames of `feed`, verified, under the test key, ending in `closed` once given.
async fn signed_forward(feed: Feed, mut closed: Option<&mut Vec<Message>>) -> (Vec<SignedFrame>, FrameVerifier) {
    let mut verifier = verifier();
    let mut frames = Vec::new();
    for sent in forwarded(feed).await {
        match sent {
            Message::Text(text) => frames.push(verifier.verify_text(&text, 0).unwrap()),
            other => closed.as_deref_mut().expect("only frames").push(other),
        }
    }
    (frames, verifier)
}

/// What `forward` sends a signed subscriber of `feed`, under the test key, until the stream ends.
async fn forwarded(feed: Feed) -> Vec<Message> {
    let mut subscriber = Subscriber::default();
    let framing = Some(framing());
    timeout(Duration::from_secs(60), forward(&mut subscriber, feed, SEND_TIMEOUT, (framing, None), (None, None, None)))
        .await
        .expect("the stream ends");
    subscriber.sent
}

/// A signed connection's framing under the test key, with five-second heartbeats.
fn framing() -> Framing {
    let time = trusted(Arc::new(TestClock::default()));
    let signing =
        Signing::new(Arc::new(EnclaveKey::test_key()), 31337, AccountId([0; 20]), Duration::from_secs(5), time);
    Framing::new(Arc::new(signing), connection(), watch::channel(Manifest::default()).1, false)
}

/// A verifier of `framing`'s connection.
fn verifier() -> FrameVerifier {
    let deployment = engine_wire::Deployment { chain_id: 31337, vault: [0; 20] };
    FrameVerifier::new(EnclaveKey::test_key().signer(), deployment, connection(), MAX_HEARTBEAT_INTERVAL_MS)
}

/// The signed connection the tests' frames are on.
fn connection() -> Connection {
    Connection::new([7; 32], "/v1/stream?signed=1&challenge=07")
}

/// Under `api.require_wrapped`, a signed connection whose client sends its quotes op unwrapped is closed with a policy
/// close frame that gives the reason.
#[tokio::test(start_paused = true)]
async fn an_unwrapped_op_closes_a_connection_that_requires_wrapping_with_its_reason() {
    let (_live, feed) = live_feed(4);
    let op = r#"{"op":"quotes","account":"0x0707070707070707070707070707070707070707","markets":[1]}"#;
    let mut subscriber =
        Subscriber { incoming: VecDeque::from([Ok(Message::Text(op.into()))]), ..Subscriber::default() };
    let (subscriptions, sealer, _sequencer) = quote_subscription(true);
    timeout(
        Duration::from_secs(60),
        forward(&mut subscriber, feed, SEND_TIMEOUT, (Some(framing()), Some(sealer)), subscriptions),
    )
    .await
    .expect("the connection closes");
    let close = subscriber.sent.iter().find_map(|sent| match sent {
        Message::Close(Some(frame)) => Some((frame.code, frame.reason.to_string())),
        _ => None,
    });
    assert_eq!(close, Some((close_code::POLICY, wrapped::UNWRAPPED_REFUSED.to_owned())));
}

/// A signed connection whose client wraps its quotes op gets every frame after it wrapped, in order, each opening to
/// a frame that verifies in the connection's chain after the clear frames before it.
#[tokio::test(start_paused = true)]
async fn every_frame_after_a_wrapped_op_goes_out_wrapped_and_verifies_in_the_chain() {
    let (_live, feed) = live_feed(4);
    let op = r#"{"op":"quotes","account":"0x0707070707070707070707070707070707070707","markets":[]}"#;
    let key = EnclaveKey::test_key();
    let encryption = key.decryption_key().encryption_key();
    let rng = &mut engine_wire::wrap::seeded_rng([5; 32]);
    let (first, mut client) =
        engine_wire::wrap::wrap(encryption, engine_wire::wrap::Exchange::Stream, op.as_bytes(), rng).unwrap();
    let mut subscriber =
        Subscriber { incoming: VecDeque::from([Ok(Message::Binary(first.into()))]), ..Subscriber::default() };
    let (subscriptions, sealer, _sequencer) = quote_subscription(false);
    let forwarding = forward(&mut subscriber, feed, SEND_TIMEOUT, (Some(framing()), Some(sealer)), subscriptions);
    let _open = timeout(Duration::from_secs(11), forwarding).await;
    let mut verifier = verifier();
    let mut wrapped = 0;
    for sent in &subscriber.sent {
        let text = match sent {
            Message::Text(text) => {
                assert_eq!(wrapped, 0, "a frame went out in the clear after a wrapped one");
                text.to_string()
            }
            Message::Binary(bytes) => {
                wrapped += 1;
                String::from_utf8(client.unwrap(bytes).expect("the frame opens in order")).unwrap()
            }
            other => panic!("{other:?}"),
        };
        verifier.verify_text(&text, 0).expect("the frame verifies in the chain");
    }
    assert!(wrapped >= 2, "the heartbeats after the op went out wrapped: {wrapped}");
}

/// Returns a quote subscription for a signed connection, its opening rejecting an unwrapped op when `require_wrapped`,
/// with where the exchange's sealer arrives and the sender of the subscription's sequencer channel. The channel's
/// receiver is dropped, so the subscription reads no quote, and these tests check only the frames and the close.
fn quote_subscription(
    require_wrapped: bool,
) -> (
    Subscriptions,
    tokio::sync::oneshot::Receiver<engine_wire::wrap::EnclaveSealer>,
    tokio::sync::mpsc::Sender<crate::sequencer::Request>,
) {
    let (tx, _rx) = tokio::sync::mpsc::channel(4);
    let (inbox, requests) = watch::channel(String::new());
    let manifest = watch::channel(Manifest::default()).1;
    let reads = Arc::new(Semaphore::new(1));
    let quotes = Quotes::new(tx.downgrade(), manifest, requests, Duration::from_millis(100), 4, reads);
    let (handoff, sealer) = tokio::sync::oneshot::channel();
    let signing = crate::test_support::signing();
    let opening = wrapped::Opening::new(signing, (require_wrapped, 1024), handoff);
    ((Some((quotes, inbox, opening)), None, None), sealer, tx)
}

// ── Helpers ──

/// A subscriber's socket. It records what it is sent and whether it was closed, or accepts nothing
/// once it stops reading. It sends `incoming`, then nothing until it disconnects.
#[derive(Default)]
struct Subscriber {
    sent: Vec<Message>,
    closed: bool,
    stopped_reading: bool,
    incoming: VecDeque<Result<Message, Error>>,
    disconnected: bool,
    /// How much of `incoming` was still unread when the first message was sent.
    input_left_at_first_send: Option<usize>,
    /// How many messages had been sent when the first of `incoming` was read.
    sent_when_first_read: Option<usize>,
    /// Publishes a tick on the channel once this many messages of `incoming` have been read.
    publish_after: Option<(usize, broadcast::Sender<Arc<StreamMsg>>)>,
    read: usize,
    /// When each message in `sent` was sent.
    sent_at: Vec<Instant>,
}

impl Stream for Subscriber {
    type Item = Result<Message, Error>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        match self.incoming.pop_front() {
            Some(incoming) => {
                if self.sent_when_first_read.is_none() {
                    self.sent_when_first_read = Some(self.sent.len());
                }
                self.read += 1;
                if let Some((after, live)) = &self.publish_after
                    && *after == self.read
                {
                    live.send(tick(0)).unwrap();
                }
                Poll::Ready(Some(incoming))
            }
            None if self.disconnected => Poll::Ready(None),
            None => Poll::Pending,
        }
    }
}

impl Sink<Message> for Subscriber {
    type Error = Error;

    fn poll_ready(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<Result<(), Error>> {
        if self.stopped_reading { Poll::Pending } else { Poll::Ready(Ok(())) }
    }

    fn start_send(mut self: Pin<&mut Self>, msg: Message) -> Result<(), Error> {
        if self.input_left_at_first_send.is_none() {
            self.input_left_at_first_send = Some(self.incoming.len());
        }
        self.sent.push(msg);
        self.sent_at.push(Instant::now());
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<Result<(), Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(mut self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<Result<(), Error>> {
        self.closed = true;
        Poll::Ready(Ok(()))
    }
}

/// A backfill that reaches a segment the log's local window let go under it, as a stream client's holds none, closes
/// the subscriber naming the archive, from which it reads on, and pages nothing.
#[tokio::test]
async fn a_backfill_that_reaches_a_removed_segment_closes_naming_the_archive_and_pages_nothing() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let dir = crate::test_support::scratch_dir("stream-removed");
    let node = crate::test_support::TestSequencer::start_legacy(&dir, 1024);
    for n in 0..2 * super::backfill::BACKFILL_BATCH {
        node.submit(crate::test_support::deposit(1, &format!("dep-{n}"))).await;
    }
    // As the window does, the segments up to the one the backfill stands in leave the host.
    let feed = removed_under(&node, &dir).await;
    let mut subscriber = Subscriber::default();
    timeout(Duration::from_secs(60), forward(&mut subscriber, feed, SEND_TIMEOUT, (None, None), (None, None, None)))
        .await
        .expect("the stream ends");
    let Some(Message::Close(Some(frame))) = subscriber.sent.last() else { panic!("no close: {:?}", subscriber.sent) };
    assert!(frame.reason.as_str().contains("public archive"), "{frame:?}");
    let paged = std::iter::from_fn(|| alerts.try_recv().ok())
        .any(|alert| alert.get("alert").is_some_and(|name| name == "stream_backfill_failed"));
    assert!(!paged, "nothing pages");
    node.stop().await;
}

/// A signed connection's backfill that reaches a removed segment ends with a signed `close` frame naming
/// the archive, a chain point, before the WebSocket close.
#[tokio::test]
async fn a_signed_backfill_that_reaches_a_removed_segment_closes_with_a_signed_close() {
    let dir = crate::test_support::scratch_dir("stream-removed-signed");
    let node = crate::test_support::TestSequencer::start_legacy(&dir, 1024);
    for n in 0..2 * super::backfill::BACKFILL_BATCH {
        node.submit(crate::test_support::deposit(1, &format!("dep-{n}"))).await;
    }
    let mut closed = Vec::new();
    let (frames, verifier) = signed_forward(removed_under(&node, &dir).await, Some(&mut closed)).await;
    let close = frames.last().expect("frames");
    let reason = "the log's next segment left this host: read on from the public archive";
    assert_eq!(close.msg, format!(r#"{{"type":"close","reason":"{reason}"}}"#));
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(close.n), None));
    assert!(
        matches!(closed.as_slice(), [Message::Close(Some(frame))] if frame.reason.as_str() == reason),
        "{closed:?}"
    );
    node.stop().await;
}

/// A feed from the start of `node`'s log in `dir` whose backfill, after its first message, finds the
/// segments up to the one it stands in gone, as the log's window removes them.
async fn removed_under(node: &crate::test_support::TestSequencer, dir: &std::path::Path) -> Feed {
    let start = Some(Offset::start_of(0));
    let mut feed = Feed::new(node.stream.subscribe(), dir.to_owned(), node.manifest.clone(), permits(), start).unheld();
    feed.next().await.unwrap().expect("the backfill's first message");
    let at = feed.backlog.back().expect("a batch read ahead").offset.seq;
    let segments = crate::log::list_segments(dir).unwrap();
    for (_, path) in segments.windows(2).filter(|pair| pair[0].0 <= at).map(|pair| &pair[0]) {
        let _ = std::fs::remove_file(path);
    }
    feed
}

/// A live-only feed on a channel of `capacity`, and the channel's sender.
fn live_feed(capacity: usize) -> (broadcast::Sender<Arc<StreamMsg>>, Feed) {
    let (live, subscriber) = broadcast::channel(capacity);
    let manifest = watch::channel(Manifest::default()).1;
    (live, Feed::new(subscriber, PathBuf::new(), manifest, permits(), None))
}

/// A tick command at `seq` whose one event makes its message `PQ_POINT_BYTES` long or more.
fn long_tick(seq: u64) -> Arc<StreamMsg> {
    let reason = "a".repeat(PQ_POINT_BYTES);
    let failed = engine_core::event::Event::CorporateActionFailed { id: "long".into(), market: 1, at: 0, reason };
    let events = Some(vec![failed]);
    let tick = CommandEntry { seal: None, sequenced: Sequenced { seq, ts: 0, cmd: Command::Tick }, events };
    Arc::new(StreamMsg::new(Offset::start_of(seq), LogEntry::Command(tick)))
}

/// A tick command at `seq`, as the stream sends it.
fn tick(seq: u64) -> Arc<StreamMsg> {
    let tick =
        CommandEntry { seal: None, sequenced: Sequenced { seq, ts: 0, cmd: Command::Tick }, events: Some(Vec::new()) };
    Arc::new(StreamMsg::new(Offset::start_of(seq), LogEntry::Command(tick)))
}

pub(super) fn permits() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(MAX_BACKFILLS))
}

/// The largest message a stream carries, a message of quotes, framed under the real signing, fits what a follower takes
/// of a frame, and the frame's fields round it fit the envelope the limit allows.
#[tokio::test]
async fn a_frame_of_the_largest_message_fits_what_a_follower_takes() {
    use crate::standby::frame_limits::{FRAME_ENVELOPE_BYTES, MAX_MESSAGE_JSON_BYTES, MAX_STREAM_FRAME_BYTES};
    // The fields outside the message: an empty one's frame, with the ML-DSA-65 chain point a long message carries.
    let empty = framing().frame(String::new()).expect("a frame").frame;
    assert!(empty.len() < FRAME_ENVELOPE_BYTES / 4, "{} bytes outside the message", empty.len());
    let message = "\"".repeat(MAX_MESSAGE_JSON_BYTES);
    let framed = framing().frame(message).expect("a frame");
    let frame = framed.frame;
    // Every quote of the message is escaped again, so the frame is twice it and the fields round it.
    assert!(frame.len() > 2 * MAX_MESSAGE_JSON_BYTES, "{} bytes", frame.len());
    assert!(frame.len() <= MAX_STREAM_FRAME_BYTES, "{} bytes over {MAX_STREAM_FRAME_BYTES}", frame.len());
    assert!(frame.len() - 2 * MAX_MESSAGE_JSON_BYTES < FRAME_ENVELOPE_BYTES);
}
