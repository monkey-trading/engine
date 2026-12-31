//! The status that a watcher builds from its own state: the last command of its copy, the checkpoint it matched last,
//! whether a majority of its providers agreed at its last read, and each check it runs.

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::test_support::scratch_dir;

/// A watcher whose read finds the vault's checkpoint matching its copy reports the copy's last command, the checkpoint
/// and a majority of its providers. Once a read fails, it reports no majority, and it still reports the checkpoint.
#[tokio::test]
async fn the_status_reports_the_copy_the_matched_checkpoint_and_the_providers_last_read() {
    let (operator, dir) = (scratch_dir("watch-status-own-operator"), scratch_dir("watch-status-own-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
    let tip = open(&operator).replica().last_seq().expect("the copy's last command");
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let before = watcher.status_now();
    assert_eq!(before.copy.map(|copy| copy.seq), Some(tip), "the copy's last command");
    assert!(before.checkpoint.is_none(), "no checkpoint matched yet");
    assert!(!before.providers.majority, "no read yet");
    let checks: Vec<(&str, bool)> = before.checks.iter().map(|check| (check.name.as_str(), check.working)).collect();
    assert_eq!(checks, [("follow", true)], "a watcher with no other section runs only the follow check");

    // The scan reads the chain at a block that the providers agree on. The test then stores the store's record of the
    // checkpoint under an ended signer epoch. The copy matches such a record by the rule in `stored.rs`.
    watcher.observed = Some((observed.at, observed.time, observed.finalized));
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let record = StoredCheckpoint {
        root: B256::from(root.0),
        prefix: held.link.0.into(),
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: observed.epoch - 1,
        ..StoredCheckpoint::absent()
    };
    watcher.stored.insert((seq, root), record);
    watcher.judge(&observed).unwrap();
    assert!(watcher.matched.contains(&(seq, root)));
    let matched = watcher.status_now();
    let checkpoint = matched.checkpoint.expect("the matched checkpoint");
    assert_eq!((checkpoint.seq, checkpoint.root), (seq, format!("{:#x}", B256::from(root.0))));
    assert!(matched.providers.majority, "the read agreed");

    watcher.unread(&anyhow::anyhow!("no quorum"));
    let unread = watcher.status_now();
    assert!(!unread.providers.majority, "a failed read leaves no majority");
    assert_eq!(unread.checkpoint.map(|checkpoint| checkpoint.seq), Some(seq), "the matched checkpoint stays");
}

/// The follow check fails from a step that finds an operator's log no longer extends the copy. It also fails once no
/// operator has served the stream for three steps. A step that follows an operator ends either failure. A watcher with
/// `[availability]` reports that check too, which fails while the last poll's read of the chain failed.
#[tokio::test]
async fn the_status_reports_each_failing_check_with_its_reason() {
    let (operator, dir) = (scratch_dir("watch-status-checks-operator"), scratch_dir("watch-status-checks-data"));
    ticks(&operator, 2).await;
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let follow = |watcher: &mut super::super::Watcher<'_, Scripted>| {
        let checks = watcher.status_now().checks;
        let check = checks.into_iter().find(|check| check.name == "follow").expect("the follow check");
        (check.working, check.detail)
    };
    let origin = "https://operator.example".to_owned();

    let rollback = crate::standby::rollback_error("another link at seq 3");
    watcher.following.note(origin.clone(), Err(rollback));
    let detail = Some("the log of https://operator.example no longer extends the copy".to_owned());
    assert_eq!(follow(&mut watcher), (false, detail), "a rollback fails the check");
    watcher.following.note(origin.clone(), Ok(()));
    assert_eq!(follow(&mut watcher), (true, None), "a step that follows ends it");

    for step in 1..=3 {
        watcher.following.note(origin.clone(), Err(anyhow::anyhow!("connection refused")));
        assert_eq!(follow(&mut watcher).0, step < 3, "step {step}");
    }
    let (_, detail) = follow(&mut watcher);
    let detail = detail.expect("a reason");
    assert!(detail.starts_with("no operator served the stream; https://operator.example"), "{detail}");
    watcher.following.note(origin, Ok(()));
    assert_eq!(follow(&mut watcher), (true, None));

    // A watcher with `[availability]` whose read of the chain failed.
    let section = crate::watch::availability::AvailabilityWatch {
        contract: Address::repeat_byte(0x0a),
        grace: std::time::Duration::from_secs(300),
        challenger: None,
        responder: None,
    };
    let ranges = crate::availability::published::Ranges::default();
    let mut availability =
        crate::watch::availability::Watch::open(&section, &dir.join("availability"), 31_337, ranges).unwrap();
    availability.fail_read_for_test("the availability challenges could not be read: no quorum");
    watcher.availability = Some(availability);
    let checks = watcher.status_now().checks;
    let names: Vec<(&str, bool)> = checks.iter().map(|check| (check.name.as_str(), check.working)).collect();
    assert_eq!(names, [("follow", true), ("availability", false)]);
    assert_eq!(checks[1].detail.as_deref(), Some("the availability challenges could not be read: no quorum"));
}

/// A chain whose providers never agree on a block, as when most of them are down.
struct Unagreed;

impl crate::watch::chain::WatchChain for Unagreed {
    async fn observe(&self) -> anyhow::Result<Observed> {
        anyhow::bail!("no majority of the providers agreed on a block")
    }

    async fn checkpoints(
        &self,
        _: u64,
        _: u64,
        _: crate::custody::BlockRef,
    ) -> anyhow::Result<(Vec<crate::custody::PostedCheckpoint>, crate::custody::BlockRef)> {
        unreachable!("no read follows a failed observation")
    }

    async fn header(&self, _: u64) -> anyhow::Result<crate::custody::BlockRef> {
        unreachable!("no read follows a failed observation")
    }

    async fn signers(
        &self,
        _: crate::custody::BlockRef,
        _: u64,
    ) -> anyhow::Result<std::collections::BTreeSet<engine_core::types::AccountId>> {
        unreachable!("no read follows a failed observation")
    }

    async fn stored(&self, _: crate::custody::BlockRef, _: u64) -> anyhow::Result<StoredCheckpoint> {
        unreachable!("no read follows a failed observation")
    }

    async fn head_verdict(
        &self,
        _: crate::custody::BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::watch::chain::HeadVerdict> {
        unreachable!("no read follows a failed observation")
    }
}

/// A watcher whose providers do not agree signs and serves a starting status while its start waits for them. The
/// status's `follow` check fails and says what the start is doing, and no majority of the providers agreed. A reader
/// therefore finds the watcher behind, not silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_starting_watcher_serves_a_status_that_says_what_it_waits_for() {
    let (operator, dir) = (scratch_dir("watch-status-starting-operator"), scratch_dir("watch-status-starting-data"));
    ticks(&operator, 2).await;
    let mut cfg = config(&dir);
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap().self_signed(&key).unwrap();
    std::fs::write(dir.join("cert.pem"), certificate.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), key.serialize_pem()).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let listen = format!(
        "address = \"127.0.0.1:{port}\"\ncertificate = {:?}\nkey = {:?}\n",
        dir.join("cert.pem"),
        dir.join("key.pem")
    );
    cfg.listen = Some(toml::from_str(&listen).unwrap());
    let total = cfg.custody.evm.as_ref().unwrap().providers.len() as u32;

    let opening = crate::watch::Watcher::open_over(&cfg, Unagreed, open(&operator));
    let read = async {
        let client = reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap();
        let url = format!("https://localhost:{port}/v1/status");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Ok(answer) = client.get(&url).send().await
                && answer.status() == 200
            {
                return answer;
            }
            assert!(std::time::Instant::now() < deadline, "no status served while the watcher starts");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    let answer = tokio::select! {
        opened = opening => panic!("the start finished with no providers: {:?}", opened.err()),
        answer = read => answer,
    };
    let header = |name: &str| answer.headers()[name].to_str().unwrap().to_owned();
    let (ecdsa, pq) = (
        header(engine_wire::watcher::STATUS_SIGNATURE_HEADER),
        header(engine_wire::watcher::STATUS_SIGNATURE_PQ_HEADER),
    );
    let body = answer.bytes().await.unwrap();
    let key = crate::watch::status::StatusKey::load_or_create(&cfg.data_dir).unwrap();
    let vault: engine_core::types::AccountId = cfg.custody.vault.parse().unwrap();
    let listed = engine_wire::watcher::ListedWatcher {
        address: key.address(),
        pq_key_id: key.pq_public_key().key_id(),
        chain_id: cfg.custody.chain_id,
        vault: vault.0,
    };
    let status = engine_wire::watcher::verify_status(&body, &ecdsa, &pq, &listed).unwrap();
    assert_eq!(status.providers, engine_wire::watcher::Providers { total, majority: false });
    let [follow] = &status.checks[..] else { panic!("one check: {:?}", status.checks) };
    assert_eq!((follow.name.as_str(), follow.working), ("follow", false));
    let detail = follow.detail.as_deref().unwrap();
    // The first status is signed as the start begins, so it says either that the watcher reads the chain or that it
    // waits for its providers.
    let reading = ["the watcher is starting, and reads the chain", "the watcher is starting, and waits for a majority"];
    assert!(reading.iter().any(|start| detail.starts_with(start)), "{detail}");
    let now = status.signed_at_ms;
    let engine_wire::watcher::Health::Behind { reasons } = engine_wire::watcher::health(&status, now, now) else {
        panic!("a starting watcher is behind")
    };
    assert!(reasons.iter().any(|reason| reason.contains("the watcher is starting")), "{reasons:?}");
}

/// The end of the start replaces the starting status with the watcher's own, which the loop then keeps up to date.
#[tokio::test]
async fn the_end_of_the_start_replaces_the_starting_status() {
    let (operator, dir) = (scratch_dir("watch-status-started-operator"), scratch_dir("watch-status-started-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let watcher = crate::watch::Watcher::open_over(&cfg, chain, open(&operator)).await.unwrap();
    assert!(!watcher.status.is_starting(), "the watcher's own status replaced the starting status");
}
