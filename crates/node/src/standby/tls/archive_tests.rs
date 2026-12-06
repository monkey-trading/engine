//! Each read of the archive and its daily snapshots through the client its source calls for: X25519MLKEM768 alone
//! from a trading server's origin, and X25519MLKEM768 first, with the classical groups after it, from a mirror, the
//! bucket, the bucket's object a trading server's `308` names, and a URL given on the command line. Each stand-in
//! records the groups the reader's hello offered, whatever the read makes of its answer.

use rustls::NamedGroup::{self, X25519, X25519MLKEM768};

use crate::archive::window::RestoreSources;
use crate::archive::{Bucket, Origins, PublishedLog, Segments};
use crate::config::{ArchiveSection, StandbySection};
use crate::daily_snapshots::{Listed, PublishedSnapshots, Takes, download, manifest};
use crate::log::{SegmentInfo, segment_name};
use crate::standby::archive::{ArchiveClient, archive_client, fetch_from, fetch_manifest};
use crate::test_support::{dev_config, scratch_dir};
use crate::tls::provider;
use crate::tls::provider::tests::{Server, classical};

/// The archive's client, certificates unchecked for the stand-ins, reading `mirrors` as mirrors.
fn client(mirrors: &[&Server]) -> ArchiveClient {
    let mirrors: Vec<String> = mirrors.iter().map(|server| server.origin()).collect();
    archive_client(true).expect("a client").with_mirrors(&mirrors)
}

/// The groups `server`'s reader offered.
async fn offered(server: Server) -> Vec<NamedGroup> {
    let hello = tokio::time::timeout(std::time::Duration::from_secs(60), server.offered).await;
    hello.expect("the reader connected").expect("the reader's hello")
}

/// Whether a reader offering `groups` takes X25519MLKEM768 alone, as from a trading server.
fn alone(groups: &[NamedGroup]) -> bool {
    groups == [X25519MLKEM768]
}

/// Whether a reader offering `groups` offers X25519MLKEM768 first and a classical group after it, as to a third party.
fn first(groups: &[NamedGroup]) -> bool {
    groups.first() == Some(&X25519MLKEM768) && groups.contains(&X25519)
}

/// A `308` to `location`.
fn moved(location: &str) -> String {
    format!("HTTP/1.1 308 Permanent Redirect\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
}

/// The test log in a bucket at `server`.
fn bucket_at(server: &Server) -> Bucket {
    let public = format!("{}/", server.origin()).parse().expect("a URL");
    Bucket::new(&public, &crate::archive::stand_in::test_log()).expect("a bucket")
}

/// A listing of the segment at seq 0, which no stand-in serves.
fn segment() -> SegmentInfo {
    SegmentInfo { file: segment_name(0), first_seq: 0, last_seq: 0, bytes: 1, sha256: "00".repeat(32) }
}

#[tokio::test]
async fn the_segment_manifest_and_a_segment_are_read_on_the_hybrid_group_alone_from_a_trading_server() {
    let (node, mirror) = (Server::start(classical()).await, Server::start(classical()).await);
    assert!(fetch_manifest(&client(&[&mirror]), &[node.origin()]).await.is_err(), "no hybrid group");
    let _ = fetch_manifest(&client(&[&mirror]), &[mirror.origin()]).await;
    assert!(alone(&offered(node).await));
    assert!(first(&offered(mirror).await));

    let (node, mirror) = (Server::start(classical()).await, Server::start(classical()).await);
    assert!(fetch_from(&client(&[&mirror]), &node.origin(), &segment().file, 1).await.is_err(), "no hybrid group");
    let _ = fetch_from(&client(&[&mirror]), &mirror.origin(), &segment().file, 1).await;
    assert!(alone(&offered(node).await));
    assert!(first(&offered(mirror).await));
}

#[tokio::test]
async fn the_snapshot_manifest_and_a_snapshot_are_read_on_the_hybrid_group_alone_from_a_trading_server() {
    let (node, mirror) = (Server::start(classical()).await, Server::start(classical()).await);
    assert!(manifest(&client(&[&mirror]), &node.origin()).await.is_err(), "no hybrid group");
    let _ = manifest(&client(&[&mirror]), &mirror.origin()).await;
    assert!(alone(&offered(node).await));
    assert!(first(&offered(mirror).await));

    let file = "00000000000000000005-0000000000.json";
    let listing =
        Listed { file: file.into(), seq: 5, index: 0, ts: 0, root: String::new(), bytes: 1, sha256: "00".repeat(32) };
    let (dir, takes) = (scratch_dir("hybrid-snapshot"), Takes { bucket: None, this_format: false });
    let node = Server::start(classical()).await;
    assert!(download(&client(&[]), &node.origin(), &dir, &listing, takes).await.is_err(), "no hybrid group");
    assert!(alone(&offered(node).await));

    // A trading server that no longer holds the snapshot names the bucket's object, which a third party serves.
    let bucket = Server::start(classical()).await;
    let node = Server::answering(provider(), moved(&format!("{}/snapshots/{file}", bucket.origin()))).await;
    assert!(download(&client(&[]), &node.origin(), &dir, &listing, takes).await.is_err(), "no snapshot served");
    assert!(alone(&offered(node).await));
    assert!(first(&offered(bucket).await));
}

#[tokio::test]
async fn a_backfill_reads_a_trading_server_on_the_hybrid_group_alone_and_the_bucket_with_classical_groups_after_it() {
    let (bucket, node) = (Server::start(classical()).await, Server::start(classical()).await);
    let origins = Origins { bucket: Some(bucket_at(&bucket)), nodes: vec![node.origin()] };
    assert!(Segments::new(&client(&[]), &origins).segment(&segment()).await.is_err(), "no segment served");
    assert!(first(&offered(bucket).await));
    assert!(alone(&offered(node).await));

    // A trading server's `308` names the bucket's object of the segment's range.
    let bucket = Server::start(classical()).await;
    let object = bucket_at(&bucket).object(0).expect("the range's object");
    let node = Server::answering(provider(), moved(object.as_str())).await;
    let origins = Origins { bucket: None, nodes: vec![node.origin()] };
    assert!(Segments::new(&client(&[]), &origins).segment(&segment()).await.is_err(), "no segment served");
    assert!(alone(&offered(node).await));
    assert!(first(&offered(bucket).await));
}

#[tokio::test]
async fn a_restore_reads_the_operator_on_the_hybrid_group_alone_and_a_mirror_with_classical_groups_after_it() {
    let (operator, mirror) = (Server::start(classical()).await, Server::start(classical()).await);
    let mut cfg = dev_config();
    let unreachable: reqwest::Url = "http://127.0.0.1:1/".parse().expect("a URL");
    cfg.archive = Some(ArchiveSection {
        endpoint: unreachable.clone(),
        bucket: "log".to_owned(),
        region: "auto".to_owned(),
        public_url: unreachable,
        access_key_id_secret: "archive_key_id".to_owned().try_into().expect("a name"),
        secret_access_key_secret: "archive_secret_key".to_owned().try_into().expect("a name"),
        lag_alert: std::time::Duration::from_secs(3600),
        local_window: None,
    });
    cfg.standby = Some(StandbySection {
        operator: operator.origin(),
        mirrors: vec![mirror.origin()],
        enclave: engine_core::types::AccountId([1; 20]),
        pq_key_id: Some(engine_core::eip712::B256::repeat_byte(1)),
        alpha_classical: false,
        poll_interval: std::time::Duration::from_secs(30),
        danger_accept_invalid_certs: false,
    });
    let sources = RestoreSources::for_config(&cfg).expect("sources").expect("an [archive]");
    assert!(sources.fetch(&mut sources.ranges(), &segment()).await.is_err(), "no source serves the segment");
    assert!(alone(&offered(operator).await));
    assert!(first(&offered(mirror).await));
}

#[test]
fn the_command_line_reads_a_url_with_classical_groups_after_the_hybrid_one() {
    // The command line runs its own runtime, so the stand-ins run on another.
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let server = runtime.block_on(Server::start(classical()));
    let (log, parent): (PublishedLog, _) = (server.origin().parse().expect("a node's URL"), scratch_dir("hybrid-cli"));
    std::fs::create_dir_all(&parent).expect("a directory to download into");
    assert!(log.local_in(&parent, None).is_err(), "the stand-in serves no archive");
    assert!(first(&runtime.block_on(offered(server))));

    let server = runtime.block_on(Server::start(classical()));
    let snapshots: PublishedSnapshots = server.origin().parse().expect("a node's URL");
    let log = scratch_dir("hybrid-command-line-log");
    std::fs::create_dir_all(&log).expect("an empty log");
    assert!(snapshots.local(&log).is_err(), "the stand-in lists no snapshots");
    assert!(first(&runtime.block_on(offered(server))));
}
