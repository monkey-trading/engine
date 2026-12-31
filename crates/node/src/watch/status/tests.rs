//! These tests check the status key's file, the signer and the route that serves the status over TLS. They also check
//! the trading server's reads of watchers' listeners.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use engine_wire::watcher::{Health, ListedWatcher, STATUS_SIGNATURE_HEADER, STATUS_SIGNATURE_PQ_HEADER, verify_status};

use super::*;
use crate::test_support::scratch_dir;
use crate::watch::ListenSection;
use crate::watch::submit::server::Listener;

fn dir(name: &str) -> PathBuf {
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The pair under which a deployment lists the watcher whose key `signer` holds.
fn listed(signer: &Signer) -> ListedWatcher {
    ListedWatcher {
        address: signer.key.address(),
        pq_key_id: signer.key.pq_public_key().key_id(),
        chain_id: 31_337,
        vault: VAULT,
    }
}

/// The vault that each test status names, `0xab00…01`.
const VAULT: [u8; 20] = {
    let mut vault = [0; 20];
    (vault[0], vault[19]) = (0xab, 1);
    vault
};

fn status(signer: &Signer) -> WatcherStatus {
    let mut status = status_frame(signer.signer(), 31_337, "0xAB00000000000000000000000000000000000001");
    status.signed_at_ms = 1_800_000_000_000;
    status
}

/// A first start makes the key, readable by its owner alone, and a later start loads the same key. A file that other
/// users can read, or that holds no key, stops the start.
#[test]
fn the_key_is_made_once_kept_for_its_owner_and_loaded_again() {
    let dir = dir("watch-status-key");
    let made = StatusKey::load_or_create(&dir).unwrap();
    let path = key::path_in(&dir);
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let loaded = StatusKey::load_or_create(&dir).unwrap();
    assert_eq!(loaded.address(), made.address());
    assert_eq!(loaded.pq_public_key(), made.pq_public_key());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let shared = format!("{:#}", StatusKey::load_or_create(&dir).err().unwrap());
    assert!(shared.contains("users other than its owner"), "{shared}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&path, "{}").unwrap();
    assert!(StatusKey::load_or_create(&dir).is_err(), "a file that holds no key");
}

/// A status is due at first and an interval after the last. What the signer publishes verifies under the pair that the
/// deployment lists, and reads back as the status signed.
#[test]
fn the_signer_publishes_a_status_that_verifies_under_its_listed_pair() {
    let mut signer = Signer::open(&dir("watch-status-signer")).unwrap();
    let board = signer.board();
    let now = Instant::now();
    assert!(signer.due(now));
    assert!(board.latest().is_none());
    let written = status(&signer);
    signer.publish(&written, now);
    let interval = Duration::from_millis(STATUS_INTERVAL_MS);
    assert!(!signer.due(now + interval - Duration::from_millis(1)), "not due again within an interval");
    assert!(signer.due(now + interval), "due again an interval on");
    let published = board.latest().unwrap();
    let verified = verify_status(&published.body, &published.ecdsa, &published.pq, &listed(&signer)).unwrap();
    assert_eq!(verified, written);
    assert_eq!(verified.vault, "0xab00000000000000000000000000000000000001", "the vault in lower case");
}

/// The signing task signs a snapshot that the loop put recently, once a status is due, at the time it signs. A snapshot
/// older than the poll interval and a minute gets a failing `loop` check. One older than the interval and ten minutes
/// is not signed, so a watcher whose loop stopped turns silent. The test sets each time, so no time passes in it.
#[test]
fn the_task_signs_a_fresh_snapshot_when_due_and_no_stale_one() {
    let mut signer = Signer::open(&dir("watch-status-snapshot")).unwrap();
    let board = signer.board();
    let (snapshot, snapshots) = snapshot();
    let poll = Duration::from_secs(5);
    let limits = Limits::for_poll(poll);
    let (wall, wall_ms) = (UNIX_EPOCH + Duration::from_millis(1_800_000_000_000), 1_800_000_000_000);
    let put = Instant::now();
    assert!(!signer.sign_due(&snapshots, limits, (wall, put)), "an empty snapshot signs nothing");
    snapshot.put_at(status(&signer), put);
    let unsigned = put + poll + SIGN_GRACE + Duration::from_millis(1);
    assert!(!signer.sign_due(&snapshots, limits, (wall, unsigned)), "a snapshot past the signing limit signs nothing");
    assert!(board.latest().is_none());
    assert!(signer.stale, "the stop is logged once");
    let on_time = put + poll + LOOP_GRACE;
    assert!(signer.sign_due(&snapshots, limits, (wall, on_time)), "a snapshot within the stage limit signs once due");
    assert!(!signer.stale, "signing again ends the stop");
    let published = board.latest().unwrap();
    let signed = verify_status(&published.body, &published.ecdsa, &published.pq, &listed(&signer)).unwrap();
    assert_eq!(signed.signed_at_ms, wall_ms, "signed at the time the task signs");
    assert!(signed.checks.iter().all(|check| check.name != "loop"), "{:?}", signed.checks);
    let interval = Duration::from_millis(STATUS_INTERVAL_MS);
    let early = on_time + interval - Duration::from_millis(1);
    assert!(!signer.sign_due(&snapshots, limits, (wall, early)), "not due again for an interval");

    // An interval on, the snapshot is past the stage limit, and it is signed with a failing `loop` check.
    let late = on_time + interval;
    assert!(signer.sign_due(&snapshots, limits, (wall, late)));
    let published = board.latest().unwrap();
    let signed = verify_status(&published.body, &published.ecdsa, &published.pq, &listed(&signer)).unwrap();
    let stage = signed.checks.iter().find(|check| check.name == "loop").expect("a loop check");
    let age = (late - put).as_secs();
    assert_eq!(stage.detail.as_deref(), Some(format!("the watcher has not finished a stage for {age} s").as_str()));
    assert!(!stage.working);
}

/// A starting status is signed whatever its age, since a start can take hours, and it carries no `loop` check. Its
/// only check is the failing `follow` check that says what the start waits for.
#[test]
fn a_starting_status_is_signed_whatever_its_age() {
    let mut signer = Signer::open(&dir("watch-status-starting-age")).unwrap();
    let board = signer.board();
    let (snapshot, snapshots) = snapshot();
    let poll = Duration::from_secs(5);
    let limits = Limits::for_poll(poll);
    let frame = status(&signer);
    let providers = engine_wire::watcher::Providers { total: 3, majority: false };
    let put = Instant::now();
    snapshot.put_starting(&frame, providers, "waits for a majority of its chain providers to agree");
    let hours = put + Duration::from_secs(10 * 3600);
    let wall = UNIX_EPOCH + Duration::from_millis(1_800_000_000_000);
    assert!(signer.sign_due(&snapshots, limits, (wall, hours)), "a starting status ten hours old is signed");
    let published = board.latest().unwrap();
    let signed = verify_status(&published.body, &published.ecdsa, &published.pq, &listed(&signer)).unwrap();
    let [follow] = &signed.checks[..] else { panic!("one check: {:?}", signed.checks) };
    assert_eq!((follow.name.as_str(), follow.working), ("follow", false));
    assert_eq!(
        follow.detail.as_deref(),
        Some("the watcher is starting, and waits for a majority of its chain providers to agree")
    );
    assert_eq!(signed.providers, providers);
    assert!(!signer.stale, "a starting status is never too old to sign");
}

/// The listener serves the newest status with both signatures to any page, answers 503 before the first, and answers
/// the evidence route 404 on a watcher that accepts no answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_listener_serves_the_newest_status_to_any_origin() {
    let dir = dir("watch-status-route");
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap().self_signed(&key).unwrap();
    std::fs::write(dir.join("cert.pem"), certificate.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), key.serialize_pem()).unwrap();
    let listen: ListenSection = toml::from_str(&format!(
        "address = \"127.0.0.1:0\"\ncertificate = {:?}\nkey = {:?}\n",
        dir.join("cert.pem"),
        dir.join("key.pem")
    ))
    .unwrap();
    let mut signer = Signer::open(&dir).unwrap();
    let listener = Listener::bind(&listen, None, signer.board()).await.expect("the listener binds");
    let url = format!("https://localhost:{}/v1/status", listener.address.port());
    let client = reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap();
    let early = client.get(&url).header("origin", "https://anywhere.example").send().await.unwrap();
    assert_eq!(early.status(), 503, "no status signed yet");
    assert_eq!(early.headers()["access-control-allow-origin"], "*");

    let written = status(&signer);
    signer.publish(&written, Instant::now());
    let served = client.get(&url).header("origin", "https://anywhere.example").send().await.unwrap();
    assert_eq!(served.status(), 200);
    let headers = served.headers().clone();
    assert_eq!(headers["access-control-allow-origin"], "*", "a public status any page may read");
    let exposed = headers["access-control-expose-headers"].to_str().unwrap();
    assert!(exposed.contains(STATUS_SIGNATURE_HEADER) && exposed.contains(STATUS_SIGNATURE_PQ_HEADER), "{exposed}");
    let (ecdsa, pq) =
        (headers[STATUS_SIGNATURE_HEADER].to_str().unwrap(), headers[STATUS_SIGNATURE_PQ_HEADER].to_str().unwrap());
    let body = served.bytes().await.unwrap();
    assert_eq!(verify_status(&body, ecdsa, pq, &listed(&signer)).unwrap(), written);
    assert_eq!(client.post(&url).send().await.unwrap().status(), 405);
    let evidence = client.post(url.replace("status", "evidence")).send().await.unwrap();
    assert_eq!(evidence.status(), 404, "a watcher that accepts no answers serves no evidence route");
    drop(listener);
}

/// A listener on a self-signed certificate for `localhost`, serving `board`'s status. It accepts 100,000 connections a
/// minute from one address, so that only the test of that limit meets it.
async fn listen(dir: &std::path::Path, board: Board) -> Listener {
    listen_limited(dir, board, 100_000).await
}

/// A listener as `listen` binds it, which accepts `connections` connections a minute from one address.
async fn listen_limited(dir: &std::path::Path, board: Board, connections: u32) -> Listener {
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap().self_signed(&key).unwrap();
    std::fs::write(dir.join("cert.pem"), certificate.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), key.serialize_pem()).unwrap();
    let text = format!(
        "address = \"127.0.0.1:0\"\ncertificate = {:?}\nkey = {:?}\nconnections_per_minute = {connections}\n",
        dir.join("cert.pem"),
        dir.join("key.pem")
    );
    Listener::bind(&toml::from_str(&text).unwrap(), None, board).await.expect("the listener binds")
}

/// Waits until `feed`'s view satisfies `done`, for up to ten seconds.
async fn until(feed: &crate::watchers::Feed, what: &str, done: impl Fn(&crate::watchers::WatchersView) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let view = feed.view();
        if done(&view) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "{what}: {view:#?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The trading server's reads of three watchers' listeners, over the hybrid TLS it reads them with, and of a fourth
/// entry that lists the first watcher's URL under the second's pair. All three are healthy at first and the fourth is
/// unverified. Once the third's listener stops and two intervals pass it is silent, and once the second's providers
/// have no majority it is behind; the gauge counts each state as the view does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_trading_server_sorts_the_watchers_it_reads_into_their_states() {
    use crate::clock::Clock as _;
    use crate::metrics::WatcherStateLabel;

    let clock = Arc::new(crate::clock::test_clock::TestClock::default());
    let mut watchers = Vec::new();
    for name in ["a", "b", "c"] {
        let dir = dir(&format!("watch-status-reads-{name}"));
        let signer = Signer::open(&dir).unwrap();
        let listener = listen(&dir, signer.board()).await;
        watchers.push((signer, Some(listener)));
    }
    let publish = |signer: &mut Signer, majority: bool| {
        let mut status = status(signer);
        let now = clock.now_ms() as u64;
        status.signed_at_ms = now;
        status.copy = Some(engine_wire::watcher::Position { seq: 1, stamp_ms: now });
        status.providers = engine_wire::watcher::Providers { total: 3, majority };
        signer.publish(&status, std::time::Instant::now());
    };
    let section = |listener: &Listener, signer: &Signer| crate::config::WatcherSection {
        url: format!("https://localhost:{}", listener.address.port()),
        address: signer.key.address().into(),
        pq_key_id: signer.key.pq_public_key().key_id().into(),
        danger_accept_invalid_certs: true,
    };
    let mut sections: Vec<_> =
        watchers.iter().map(|(signer, listener)| section(listener.as_ref().unwrap(), signer)).collect();
    sections.push(crate::config::WatcherSection { url: sections[0].url.clone(), ..sections[1].clone() });
    for (signer, _) in &mut watchers {
        publish(signer, true);
    }
    let feed = crate::watchers::Feed::new(&sections, (31_337, VAULT), clock.clone(), None);
    let metrics = Arc::new(crate::metrics::Metrics::new());
    let mut tasks = tokio::task::JoinSet::new();
    let every = (Duration::from_millis(50), Duration::from_millis(20));
    let feed = crate::watchers::spawn_every(feed, metrics.clone(), &mut tasks, every, false).unwrap().expect("a feed");
    let states = |view: &crate::watchers::WatchersView| -> Vec<String> {
        let json = serde_json::to_value(view).unwrap();
        json["watchers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|watcher| watcher["state"].as_str().unwrap().to_owned())
            .collect()
    };
    until(&feed, "three healthy and one unverified", |view| {
        states(view) == ["healthy", "healthy", "healthy", "unverified"]
    })
    .await;

    // The third stops, and two intervals pass while the others sign on.
    watchers[2].1.take();
    clock.advance(Duration::from_millis(60_001));
    for (signer, _) in &mut watchers[..2] {
        publish(signer, true);
    }
    until(&feed, "the stopped watcher silent", |view| states(view) == ["healthy", "healthy", "silent", "unverified"])
        .await;

    // The second's providers have no majority.
    publish(&mut watchers[1].0, false);
    until(&feed, "the starved watcher behind", |view| states(view) == ["healthy", "behind", "silent", "unverified"])
        .await;
    let gauge = |state| metrics.watchers.get_or_create(&WatcherStateLabel { state }).get();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while gauge("behind") != 1 {
        assert!(std::time::Instant::now() < deadline, "the gauge counts the behind watcher");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!([gauge("healthy"), gauge("silent"), gauge("unverified")], [1, 1, 1]);
    let Health::Unverified { reason } = &feed.view().watchers[3].health else { panic!("unverified") };
    assert!(reason.contains("another address"), "{reason}");

    // The reads stop, as at the end of a member's turn, and the gauge then exports no state.
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    assert!(!metrics.encode().contains("engine_watchers{"), "the gauge is cleared once the reads stop");
}

/// A status whose body is larger than the trading server's bound of 64 KiB is not read, and the watcher is silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_past_the_bound_is_not_read() {
    let dir = dir("watch-status-oversized");
    let mut signer = Signer::open(&dir).unwrap();
    let listener = listen(&dir, signer.board()).await;
    let mut written = status(&signer);
    written.release = "x".repeat(70 * 1024);
    signer.publish(&written, Instant::now());
    let section = crate::config::WatcherSection {
        url: format!("https://localhost:{}", listener.address.port()),
        address: signer.key.address().into(),
        pq_key_id: signer.key.pq_public_key().key_id().into(),
        danger_accept_invalid_certs: true,
    };
    let clock = Arc::new(crate::clock::test_clock::TestClock::default());
    let feed = crate::watchers::Feed::new(&[section], (31_337, VAULT), clock, None);
    let metrics = Arc::new(crate::metrics::Metrics::new());
    let mut tasks = tokio::task::JoinSet::new();
    let every = (Duration::from_millis(50), Duration::from_millis(20));
    let feed = crate::watchers::spawn_every(feed, metrics, &mut tasks, every, false).unwrap().expect("a feed");
    until(&feed, "the oversized status unread", |view| {
        matches!(&view.watchers[0].health, Health::Silent { reason } if reason.contains("more than 65536 bytes"))
    })
    .await;
    tasks.abort_all();
    drop(listener);
}

/// A listener that serves only the status still limits the connections that each client address opens in a minute. It
/// closes the connection past the limit before its TLS handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_listener_limits_each_addresss_connections() {
    let dir = dir("watch-status-connections");
    let mut signer = Signer::open(&dir).unwrap();
    let listener = listen_limited(&dir, signer.board(), 1).await;
    let written = status(&signer);
    signer.publish(&written, Instant::now());
    let url = format!("https://localhost:{}/v1/status", listener.address.port());
    // Each request uses a new client, so that each request opens its own connection.
    let fresh =
        || reqwest::Client::builder().danger_accept_invalid_certs(true).pool_max_idle_per_host(0).build().unwrap();
    assert_eq!(fresh().get(&url).send().await.unwrap().status(), 200, "the first connection of the minute");
    assert!(fresh().get(&url).send().await.is_err(), "the second connection of the minute is closed");
    drop(listener);
}
