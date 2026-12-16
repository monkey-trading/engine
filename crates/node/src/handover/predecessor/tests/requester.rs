//! A successor the vault's own release names, with no turn naming the operator, held to its own enclave:
//! an enclave on that release gets neither the keys nor the secrets without the admission of its own
//! standby key, which signs its request, by the operator this log records while rotation is off, or the
//! operator the registry names while it is on; an admission by another key, of another enclave's key or
//! for another release admits nothing; and a stopped holder admits by the key its log held at the stop.

use super::*;

use engine_core::eip712;
use k256::ecdsa::SigningKey;

use super::assignment::logged;
use crate::handover::admission::Admission;
use crate::handover::quorum::Named;
use crate::handover::signatures::{Signed, signed};
use crate::handover::{Requester, Signatures, StandbySignature};
use crate::secrets::tests::operator_key;
use crate::standby_key::StandbyKeys;

/// The successor's standby key, which signs its requests, and the key whose admission of it the
/// successor sends, if any: the dev config's operator's unless a test sets another.
pub(super) struct Requesting {
    pub(super) keys: Arc<StandbyKeys>,
    admission: Mutex<Option<Admission>>,
    admitter: Mutex<Option<SigningKey>>,
}

impl Requesting {
    /// Standby keys sealed for the test `name`, admitted by the dev config's operator.
    pub(super) fn new(name: &str) -> Self {
        let keys = Arc::new(StandbyKeys::for_test(&scratch_dir(&format!("{name}-standby"))));
        Self { keys, admission: Mutex::new(None), admitter: Mutex::new(Some(operator_key())) }
    }
}

impl Exchange {
    /// What the successor signs its requests with: its standby key, and the admission it sends.
    pub(super) fn requester(&self) -> Requester {
        let set = self.requesting.admission.lock().unwrap().clone();
        let admitter = self.requesting.admitter.lock().unwrap().clone();
        let admission = set.or_else(|| admitter.map(|signer| self.admission(&signer)));
        Requester { key: self.requesting.keys.clone(), admission }
    }

    /// `signer`'s admission of the successor's standby key for the successor's release.
    pub(super) fn admission(&self, signer: &SigningKey) -> Admission {
        Admission::sign(signer, self.domain(), standby_of(&self.requesting.keys), self.upgrade().id())
    }

    /// Has the successor send `signer`'s admission of its standby key, or none.
    pub(super) fn admit_by(&self, signer: Option<SigningKey>) {
        *self.requesting.admission.lock().unwrap() = None;
        *self.requesting.admitter.lock().unwrap() = signer;
    }

    /// Has the successor send `admission` as it is, or none.
    pub(super) fn send_admission(&self, admission: Option<Admission>) {
        *self.requesting.admitter.lock().unwrap() = None;
        *self.requesting.admission.lock().unwrap() = admission;
    }

    /// Connects as a successor running `UPGRADE`, takes the connection's challenge, and builds a
    /// request that names the successor's config but whose quote binds `quoted`, signed by its standby key:
    /// the stream, the report data bound to the standby key, and the request.
    pub(super) async fn connect(&self, quoted: [u8; 32]) -> (TcpStream, [u8; 64], Request) {
        self.connect_with(quoted, |report_data| self.signed(report_data)).await
    }

    /// `connect`, the request's report data and what signs it as `sign` makes them of the report data the
    /// standby key is not bound to yet.
    pub(super) async fn connect_with(
        &self,
        quoted: [u8; 32],
        sign: impl FnOnce([u8; 64]) -> crate::handover::signatures::Signed,
    ) -> (TcpStream, [u8; 64], Request) {
        let mut stream = TcpStream::connect(&self.address).await.unwrap();
        let challenge: Challenge = receive(&mut stream).await.unwrap();
        let challenge: [u8; 32] = hex::decode(challenge.nonce).unwrap().try_into().unwrap();
        let (_, public) = <Kx as hpke::Kem>::gen_keypair();
        let public = hpke::Serializable::to_bytes(&public).to_vec();
        let reads = crate::handover::tail::version_name(engine_core::protocol::ProtocolVersion::LATEST);
        let report_data = request_report_data(self.domain(), &challenge, &public, &quoted, &reads);
        let signed = sign(report_data);
        let platform = Platform { launch_digest: UPGRADE, policy: 0, tcb: 0 };
        let quoting = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "https://kds.test" };
        let evidence = evidence::produce(&quoting, &MockAttestor, &platform, signed.request).await.unwrap();
        let config_sha256 = hex::encode(self.successor.file_sha256);
        let message = Request {
            public_key: hex::encode(&public),
            kem: Some(KEM_ID),
            key_set: Some(crate::handover::KEY_SET_FORMAT),
            config_sha256,
            log_tip: None,
            tail: None,
            reads,
            secrets_only: false,
            binding: None,
            signatures: Some(crate::handover::SIGNATURES),
            standby: signed.standby,
            standby_signature: signed.standby_signature,
            admission: signed.admission,
            evidence,
        };
        (stream, signed.request, message)
    }

    /// A request's `report_data` bound to the successor's standby key, which signs it on both halves, with the
    /// admission the successor sends: what a request to a holder with hybrid signatures carries.
    pub(super) fn signed(&self, report_data: [u8; 64]) -> Signed {
        signed(self.domain(), report_data, Some(&self.requester()), Signatures::Hybrid).unwrap()
    }
}

/// `keys`' hybrid signature over `digest`, as a request carries it.
pub(super) fn standby_signed(keys: &StandbyKeys, digest: [u8; 32]) -> StandbySignature {
    let signed = keys.sign_hybrid(digest).unwrap();
    StandbySignature {
        key: keys.address(),
        pq_public_key: keys.pq_public_key().to_base64(),
        signature: signed.ecdsa,
        pq_signature: signed.pq,
    }
}

/// `keys`' address and its ML-DSA-65 key's id, as an admission names them.
pub(super) fn standby_of(keys: &StandbyKeys) -> (AccountId, [u8; 32]) {
    (keys.address(), keys.pq_public_key().key_id())
}

/// Writes `signer`'s admission of the standby key that a successor running `UPGRADE` under `cfg` seals
/// in its sealing directory, as the operator places it there.
pub(super) fn admit_in(cfg: &NodeConfig, signer: &SigningKey) {
    let dir = &cfg.tee.sealing.as_ref().unwrap().dir;
    let sealer = Box::new(MockSealer { launch_digest: UPGRADE });
    let key = standby_of(&StandbyKeys::open_or_seal(dir, sealer, cfg.file_sha256).unwrap());
    let release = Release { launch_digest: UPGRADE, config_sha256: cfg.file_sha256 }.id();
    let admission = Admission::sign(signer, domain_of(cfg), key, release);
    let file = dir.join(crate::handover::admission::ADMISSION_FILE);
    std::fs::write(file, serde_json::to_vec(&admission).unwrap()).unwrap();
}

/// A key of `seed`, and its address.
fn key(seed: u8) -> (SigningKey, AccountId) {
    let key = SigningKey::from_slice(&[seed; 32]).unwrap();
    let address = eip712::address(key.verifying_key());
    (key, address)
}

#[tokio::test]
async fn a_successor_on_the_vaults_release_takes_the_keys_only_with_the_log_operators_admission() {
    let mut exchange = Exchange::start("handover-release-admission").await;
    exchange.make_upgrade_current();
    let (domain, upgrade) = (exchange.domain(), exchange.upgrade().id());
    let own = standby_of(&exchange.requesting.keys);
    let another_enclave = standby_of(&StandbyKeys::for_test(&scratch_dir("handover-release-admission-other")));
    let another_pq = (own.0, another_enclave.1);
    let cases = [
        ("no admission", None, "no admission names it"),
        ("another key's admission", Some(exchange.admission(&key(0x77).0)), "is signed by"),
        (
            "the operator's admission of another enclave's key",
            Some(Admission::sign(&operator_key(), domain, another_enclave, upgrade)),
            "the admission names standby key",
        ),
        (
            "the operator's admission of the key with another ML-DSA-65 key",
            Some(Admission::sign(&operator_key(), domain, another_pq, upgrade)),
            "the admission names standby key",
        ),
        (
            "the operator's admission for another release",
            Some(Admission::sign(&operator_key(), domain, own, [0x99; 32])),
            "the admission names standby key",
        ),
    ];
    for (what, admission, refusal) in cases {
        exchange.send_admission(admission);
        let err = exchange.take().await.err().unwrap_or_else(|| panic!("{what}: the keys moved"));
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
        exchange.assert_kept(what);
    }

    // The operator's admission sent with a request its standby key did not sign.
    exchange.admit_by(Some(operator_key()));
    let admission = exchange.requester().admission;
    let unsigned = |request| Signed { request, standby: None, standby_signature: None, admission };
    let (mut stream, _, request) = exchange.connect_with(exchange.successor.file_sha256, unsigned).await;
    send(&mut stream, &request).await.unwrap();
    let reply = timeout(Duration::from_secs(5), receive(&mut stream)).await.expect("no answer in time").unwrap();
    let Reply::Refused { reason } = reply else { panic!("keys for a request no standby key signed") };
    assert!(reason.contains("carries no hybrid signature by a standby key"), "{reason}");
    exchange.assert_kept("no standby signature");

    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    exchange.take().await.expect("the enclave the operator admitted took the keys");
    timeout(Duration::from_secs(5), exchange.run).await.expect("the predecessor ended").unwrap().unwrap();
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
}

#[tokio::test]
async fn a_successor_on_the_vaults_release_takes_no_secrets_without_the_log_operators_admission() {
    let mut exchange = Exchange::start("handover-release-admission-secrets").await;
    exchange.make_upgrade_current();
    exchange.secrets.replace(crate::secrets::tests::full(3, "a").sign(exchange.domain(), &operator_key())).unwrap();
    for (what, signer, refusal) in
        [("no admission", None, "no admission names it"), ("another key's", Some(key(0x77).0), "is signed by")]
    {
        exchange.admit_by(signer);
        let err = format!("{:#}", exchange.fetch(exchange.operator()).await.expect_err(what));
        assert!(err.contains(refusal), "{what}: {err}");
    }
    exchange.admit_by(Some(operator_key()));
    let signed = exchange.fetch(exchange.operator()).await.expect("the enclave the operator admitted took the secrets");
    assert_eq!(signed.bundle, crate::secrets::tests::full(3, "a"));
    exchange.assert_kept("moving the secrets");
}

/// While rotation is on and no turn names the operator, as when an election hands over before any
/// schedule exists, the operator the registry names, through the custody quorum, answers for its release.
#[tokio::test]
async fn with_rotation_on_only_the_named_operators_admin_key_admits_a_successor_on_the_vaults_release() {
    let mut exchange = Exchange::start("handover-named-admission").await;
    exchange.make_upgrade_current();
    exchange.rotation.latest.store(true, Ordering::SeqCst);
    exchange.rotation.finalized.store(true, Ordering::SeqCst);
    let (admin, admin_key) = key(0x66);
    let named = Named { admin_key, admin_pq_key_id: alloy::primitives::B256::ZERO, release: exchange.upgrade().id() };
    exchange.majority.reads.lock().unwrap().named = Some(Some(named));
    let cases = [
        ("the log operator's admission", Some(operator_key()), "is signed by"),
        ("no admission", None, "no admission names it"),
    ];
    for (what, signer, refusal) in cases {
        exchange.admit_by(signer);
        let err = exchange.take().await.err().unwrap_or_else(|| panic!("{what}: the keys moved"));
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
        exchange.assert_kept(what);
    }
    exchange.admit_by(Some(admin));
    for (what, named, refusal) in [
        (
            "a registry naming another release",
            Some(Named { release: [0x99; 32], ..named }),
            "the registry names release",
        ),
        ("a registry naming no operator", None, "names no registry"),
    ] {
        exchange.majority.reads.lock().unwrap().named = Some(named);
        let err = exchange.take().await.err().unwrap_or_else(|| panic!("{what}: the keys moved"));
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
        exchange.assert_kept(what);
    }

    exchange.majority.reads.lock().unwrap().named = Some(Some(named));
    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    exchange.take().await.expect("the enclave the named operator admitted took the keys");
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
}

/// A registry naming the log's own operator address, by its address alone, answers with the pair the log records:
/// that key's ECDSA half alone, or with another ML-DSA-65 key's half, admits nothing.
#[tokio::test]
async fn a_registry_naming_the_log_operator_admits_only_with_both_halves_of_its_recorded_pair() {
    let mut exchange = Exchange::start("handover-named-hybrid").await;
    exchange.make_upgrade_current();
    exchange.rotation.latest.store(true, Ordering::SeqCst);
    exchange.rotation.finalized.store(true, Ordering::SeqCst);
    let named = Named {
        admin_key: exchange.operator(),
        admin_pq_key_id: alloy::primitives::B256::ZERO,
        release: exchange.upgrade().id(),
    };
    exchange.majority.reads.lock().unwrap().named = Some(Some(named));
    let hybrid = exchange.admission(&operator_key());
    let other_pq = Admission { pq: exchange.admission(&key(0x77).0).pq, ..hybrid.clone() };
    let cases = [
        ("the ECDSA half alone", Admission { pq: None, ..hybrid.clone() }, "carries no ML-DSA-65 signature"),
        ("another key's ML-DSA-65 half", other_pq, "ML-DSA-65 signature is not key"),
    ];
    for (what, admission, refusal) in cases {
        exchange.send_admission(Some(admission));
        let err = exchange.take().await.err().unwrap_or_else(|| panic!("{what}: the keys moved"));
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
        exchange.assert_kept(what);
    }
    exchange.send_admission(Some(hybrid));
    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    exchange.take().await.expect("the enclave both halves admitted took the keys");
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
}

/// From `V111` the registry names an ML-DSA-65 key id beside the operator it names, so an admission by that operator's
/// admin key, another than the log's operator, needs both halves under that id: its ECDSA half alone, or with another
/// key's ML-DSA-65 half, admits nothing.
#[tokio::test]
async fn a_registry_named_operator_admits_only_with_the_ml_dsa_key_the_registry_names_beside_it() {
    let mut exchange = Exchange::start("handover-named-pair").await;
    exchange.make_upgrade_current();
    exchange.rotation.latest.store(true, Ordering::SeqCst);
    exchange.rotation.finalized.store(true, Ordering::SeqCst);
    let (admin, admin_key) = key(0x66);
    let admin_pq_key_id = crate::admin::PqKey::twin(&admin).public_key().key_id();
    let named = Named { admin_key, admin_pq_key_id, release: exchange.upgrade().id() };
    exchange.majority.reads.lock().unwrap().named = Some(Some(named));
    let hybrid = exchange.admission(&admin);
    let other_pq = Admission { pq: exchange.admission(&key(0x77).0).pq, ..hybrid.clone() };
    let cases = [
        ("the ECDSA half alone", Admission { pq: None, ..hybrid.clone() }, "carries no ML-DSA-65 signature"),
        ("another key's ML-DSA-65 half", other_pq, "ML-DSA-65 signature is not key"),
    ];
    for (what, admission, refusal) in cases {
        exchange.send_admission(Some(admission));
        let err = exchange.take().await.err().unwrap_or_else(|| panic!("{what}: the keys moved"));
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
        exchange.assert_kept(what);
    }
    exchange.send_admission(Some(hybrid));
    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    exchange.take().await.expect("the enclave both halves admitted took the keys");
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
}

/// Once its sequencer is gone, a stopped holder still admits by the operator key its log held at the stop.
#[tokio::test]
async fn a_stopped_holder_admits_by_the_operator_key_its_log_held_at_the_stop() {
    let (engine, run, ..) = logged("handover-retained-operator-log");
    let mut exchange = Exchange::start_logged("handover-retained-operator", Some(engine.clone())).await;
    exchange.make_upgrade_current();
    let (reply, answered) = oneshot::channel();
    let read = Box::new(move |engine: &engine_core::Engine| {
        let _ = reply.send(engine.operator().map(|operator| operator.address));
    });
    engine.send(crate::sequencer::Request::Query(read)).await.unwrap();
    let operator = dev_config().operator().unwrap().address;
    assert_eq!(answered.await.unwrap(), Some(operator), "the log's operator key is the dev config's");
    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    // The first successor stops the holder and never confirms; then the sequencer ends.
    let (mut stream, _, request) = exchange.connect(exchange.successor.file_sha256).await;
    send(&mut stream, &request).await.unwrap();
    assert!(matches!(receive(&mut stream).await.unwrap(), Reply::Keys { .. }));
    drop((stream, engine));
    timeout(Duration::from_secs(5), run).await.expect("the sequencer ended").unwrap().unwrap();

    exchange.admit_by(Some(key(0x77).0));
    let err = exchange.take().await.err().expect("keys for another key's admission once the sequencer is gone");
    assert!(format!("{err:#}").contains("is signed by"), "{err:#}");
    exchange.admit_by(Some(operator_key()));
    exchange.take().await.expect("the operator key retained at the stop admitted the successor");
    timeout(Duration::from_secs(5), exchange.run).await.expect("the predecessor ended").unwrap().unwrap();
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
}

/// A holder from before the standby check names none in its challenge and refuses a request with a field it does
/// not read: the successor sends it no standby signature and no admission. One from before hybrid signatures names
/// none, and reads the standby key's ECDSA half and an admission from before the ML-DSA-65 id alone: the
/// successor sends it the ECDSA half, and no admission naming the id. One with them gets the hybrid signature and
/// the admission naming the id, and no ECDSA half alone; the admission carries its ML-DSA-65 half only to a holder
/// that reads one, and to one from before it only the fields that holder's admission has.
#[tokio::test]
async fn a_successor_signs_its_request_only_as_the_holders_challenge_asks() {
    let exchange = Exchange::start("handover-older-holder").await;
    let (requester, platform) = (exchange.requester(), Platform { launch_digest: UPGRADE, policy: 0, tcb: 0 });
    let collateral = crate::handover::evidence::CollateralCache::new(Duration::from_secs(60));
    let hybrid = Some(crate::handover::SIGNATURES);
    let cases = [
        ("a holder from before the standby check", false, None, false, &[][..]),
        ("a holder from before hybrid signatures", true, None, false, &["standby_signature"][..]),
        (
            "a holder from before the admission's ML-DSA-65 half",
            true,
            hybrid,
            false,
            &["signatures", "standby", "admission"][..],
        ),
        (
            "a holder reading the admission's ML-DSA-65 half",
            true,
            hybrid,
            true,
            &["signatures", "standby", "admission"][..],
        ),
    ];
    for (what, asks, signatures, admission_pq, sent) in cases {
        let holder = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = holder.local_addr().unwrap().to_string();
        let asked = tokio::spawn(async move {
            let (mut stream, _) = holder.accept().await.unwrap();
            send(
                &mut stream,
                &Challenge {
                    nonce: hex::encode([0x5c; 32]),
                    standby: asks,
                    kem: Some(KEM_ID),
                    key_set: Some(crate::handover::KEY_SET_FORMAT),
                    signatures,
                    admission_pq,
                },
            )
            .await
            .unwrap();
            receive::<serde_json::Value>(&mut stream).await.unwrap()
        });
        let parts = (None, Some(&requester));
        let asking = crate::handover::successor::ask(
            &exchange.successor,
            &address,
            &MockAttestor,
            &platform,
            (None, None),
            parts,
            &collateral,
        );
        assert!(asking.await.is_err(), "{what}: keys from a holder that sent none");
        let request = asked.await.unwrap();
        for field in ["signatures", "standby", "standby_signature", "admission"] {
            assert_eq!(request.get(field).is_some(), sent.contains(&field), "{what}: {field}");
        }
        if let Some(admission) = request.get("admission").and_then(|admission| admission.as_object()) {
            let mut fields: Vec<_> = admission.keys().map(String::as_str).collect();
            fields.sort_unstable();
            let expected = if admission_pq {
                &["key", "pq", "pq_key_id", "release", "signature"][..]
            } else {
                &["key", "pq_key_id", "release", "signature"][..]
            };
            assert_eq!(fields, expected, "{what}");
        }
    }
}
