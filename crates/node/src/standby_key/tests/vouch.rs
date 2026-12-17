use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::*;
use crate::clock::Clock;
use crate::clock::test_clock::TestClock;
use crate::config::TeeProvider;
use crate::handover::evidence::{self, Peer, Quoting, same_policy};
use crate::standby_key::vouch::{
    MAX_VOUCH_LIFETIME, Pair, StandbyRegistration, VouchReply, VouchRequest, Voucher, answer, quoted, report_data,
    request, vouch_digest,
};
use crate::tee::{EnclaveKey, MockAttestor};
use crate::trusted_time::{Sample, TrustedClock};

const QUOTING: Quoting<'static> = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "" };
const NOW: u64 = (NOW_MS / 1000) as u64;

#[test]
fn the_vouch_digest_matches_the_schedule_byte_for_byte() {
    // The same inputs `cast` hashed as `abi.encode(keccak256("engine.standby-vouch.v2"), 31337, …)`: the
    // deployment, the candidate, the key, its ML-DSA-65 key's id, its blob's two code hashes, the release, the
    // nonce and the expiry.
    let domain = StandbyDomain {
        chain_id: 31337,
        vault: Address::repeat_byte(0x11),
        registry: Address::repeat_byte(0x22),
        schedule: Address::repeat_byte(0x33),
    };
    let pair = Pair { key: AccountId([0x55; 20]), pq_key_id: [0x57; 32], code_hashes: [[0x58; 32], [0x59; 32]] };
    let digest = vouch_digest(&domain, AccountId([0x44; 20]), &pair, [0x66; 32], 7, 99);
    assert_eq!(hex::encode(digest), "d6f2aa6528cff1162ca35502de85a1ac43bec2b8b82ef63e0208f41120ea5977");
    // Signed raw by key 0x1234, as `cast wallet sign --no-hash` signs it.
    let mut secret = [0u8; 32];
    secret[30..].copy_from_slice(&0x1234u16.to_be_bytes());
    let key = EnclaveKey::from_secret(&secret);
    assert_eq!(
        key.sign_digest(digest),
        "0xdd4f3568a5f9728277e250d272be2632144abf7166b1668b2f18f56bd52a474d62f4ce3eb31d37cf7ce84742a187f321af3b\
         21c03a18c2e808a443f303b267c71b"
    );
    // Each half of the pair moves it: the ML-DSA-65 key's id and either code hash.
    for changed in [
        Pair { pq_key_id: [0x5a; 32], ..pair },
        Pair { code_hashes: [[0x5a; 32], [0x59; 32]], ..pair },
        Pair { code_hashes: [[0x58; 32], [0x5a; 32]], ..pair },
    ] {
        assert_ne!(vouch_digest(&domain, AccountId([0x44; 20]), &changed, [0x66; 32], 7, 99), digest);
    }
}

#[test]
fn the_report_data_binds_every_field() {
    let (candidate, tls, nonce, expiry) = (AccountId([0x44; 20]), [0x66; 32], 7, 99);
    let key = (AccountId([0x55; 20]), [0x57; 32]);
    let base = report_data(&DOMAIN, candidate, key, &tls, &release(), nonce, expiry);
    assert_eq!(base[32..], [0u8; 32]);
    let other = |byte: u8| AccountId([byte; 20]);
    let changed = [
        (
            "chain",
            report_data(&StandbyDomain { chain_id: 1, ..DOMAIN }, candidate, key, &tls, &release(), nonce, expiry),
        ),
        ("vault", report_data(&StandbyDomain { vault: SCHEDULE, ..DOMAIN }, candidate, key, &tls, &release(), 7, 99)),
        (
            "registry",
            report_data(&StandbyDomain { registry: VAULT, ..DOMAIN }, candidate, key, &tls, &release(), 7, 99),
        ),
        ("candidate", report_data(&DOMAIN, other(0x45), key, &tls, &release(), nonce, expiry)),
        ("key", report_data(&DOMAIN, candidate, (other(0x56), key.1), &tls, &release(), nonce, expiry)),
        ("ML-DSA-65 key", report_data(&DOMAIN, candidate, (key.0, [0x58; 32]), &tls, &release(), nonce, expiry)),
        ("TLS key", report_data(&DOMAIN, candidate, key, &[0x67; 32], &release(), nonce, expiry)),
        (
            "measurement",
            report_data(&DOMAIN, candidate, key, &tls, &Release { launch_digest: [0x12; 48], ..release() }, 7, 99),
        ),
        (
            "config",
            report_data(&DOMAIN, candidate, key, &tls, &Release { config_sha256: [0xc2; 32], ..release() }, 7, 99),
        ),
        ("nonce", report_data(&DOMAIN, candidate, key, &tls, &release(), nonce + 1, expiry)),
        ("expiry", report_data(&DOMAIN, candidate, key, &tls, &release(), nonce, expiry + 1)),
    ];
    for (field, data) in changed {
        assert_ne!(data, base, "a changed {field} left the report data unchanged");
    }
}

#[tokio::test]
async fn a_request_quotes_its_own_report_data_with_a_fresh_nonce_and_a_bounded_expiry() {
    let keys = fresh_in(&scratch_dir("vouch-request")).await;
    let first = request(&QUOTING, &MockAttestor, &keys, &DOMAIN, CANDIDATE, NOW_MS).await.unwrap();
    let second = request(&QUOTING, &MockAttestor, &keys, &DOMAIN, CANDIDATE, NOW_MS).await.unwrap();
    assert_ne!(first.nonce, second.nonce, "two requests share a nonce");
    assert_eq!(first.expiry, NOW + 30 * 60);
    assert!(first.expiry < NOW + MAX_VOUCH_LIFETIME.as_secs());
    assert_eq!((first.candidate, first.key), (CANDIDATE, keys.address()));
    assert_eq!(first.tls_public_key_sha256.0, keys.tls_public_key_sha256());
    assert_eq!(first.pq_public_key, keys.pq_public_key().to_base64(), "the request names the ML-DSA-65 key");
    let tls = keys.tls_public_key_sha256();
    let key = (keys.address(), keys.pq_public_key().key_id());
    let bound = report_data(&DOMAIN, CANDIDATE, key, &tls, &release(), first.nonce, first.expiry);
    let peer = evidence::verify(TeeProvider::Mock, &[], &first.evidence, &bound, None, None).unwrap();
    assert_eq!(peer.launch_digest, LAUNCH);
}

#[tokio::test]
async fn the_operator_vouches_with_the_vaults_signer_key() {
    let chain = registered();
    let signer = EnclaveKey::generate();
    chain.set(|chain| chain.signer = Address::from(signer.address()));
    let (member, request) = requested("vouch-operator", NOW + 1800).await;
    let trusted = trusted();
    let reply = answer(&request, &voucher(&trusted, &chain, Some(&signer), None)).await.unwrap();
    assert_eq!(reply.voucher, AccountId(signer.address()));
    assert_eq!(reply.voucher_pq_public_key, signer.pq_public_key().to_base64());
    let registration = StandbyRegistration::new(&DOMAIN, &request, &reply).unwrap();
    assert_eq!(
        registration,
        StandbyRegistration {
            key: member.address(),
            pq_public_key: member.pq_public_key().clone(),
            code_hashes: engine_wire::pq_blob::code_hashes(member.pq_public_key()),
            nonce: request.nonce,
            expiry: request.expiry,
            vouch: reply.vouch,
            pq_vouch: engine_wire::decode_pq_signature(&reply.pq_vouch).unwrap(),
            voucher: crate::tee::SignerPair {
                address: reply.voucher,
                pq_key_id: B256::from(signer.pq_public_key().key_id())
            },
        }
    );
    // Both halves sign the digest naming the member's pair: its ML-DSA-65 key's id and its blob's code hashes.
    let pair = Pair {
        key: member.address(),
        pq_key_id: member.pq_public_key().key_id(),
        code_hashes: engine_wire::pq_blob::code_hashes(member.pq_public_key()),
    };
    let digest = vouch_digest(&DOMAIN, CANDIDATE, &pair, release().id(), request.nonce, request.expiry);
    let identity = engine_wire::Signer::hybrid(signer.address(), signer.pq_public_key().clone());
    engine_wire::verify_hybrid(&identity, &digest, &reply.vouch.to_string(), Some(&reply.pq_vouch)).unwrap();
}

#[tokio::test]
async fn a_promotable_standby_key_vouches_and_an_unlisted_one_refuses() {
    let chain = registered();
    let (_, request) = requested("vouch-standby-member", NOW + 1800).await;
    let own = fresh_in(&scratch_dir("vouch-standby-voucher")).await;
    // The enclave also holds a turn key the vault no longer names.
    let stale = EnclaveKey::generate();
    let trusted = trusted();
    let err = answer(&request, &voucher(&trusted, &chain, Some(&stale), Some(&own))).await.unwrap_err();
    assert!(format!("{err:#}").contains("holds neither"), "an unlisted standby key vouched: {err:#}");

    let other = AccountId([0x98; 20]);
    chain.list_promotable(other, own.address());
    let reply = answer(&request, &voucher(&trusted, &chain, Some(&stale), Some(&own))).await.unwrap();
    assert_eq!(reply.voucher, own.address());
    let registration = StandbyRegistration::new(&DOMAIN, &request, &reply).unwrap();
    assert_eq!(registration.voucher.pq_key_id, B256::from(own.pq_public_key().key_id()), "the standby key's own");

    // Voided again, as by its member's release move: it no longer vouches.
    chain.set(|chain| chain.promotable.clear());
    assert!(answer(&request, &voucher(&trusted, &chain, None, Some(&own))).await.is_err(), "a voided key vouched");
}

#[tokio::test]
async fn a_substituted_key_or_a_quote_over_other_report_data_is_refused() {
    let (chain, signer) = operated();
    let (_, request) = requested("vouch-substituted", NOW + 1800).await;
    let trusted = trusted();
    let changes = [
        ("key", (|r: &mut VouchRequest| r.key = AccountId([0x99; 20])) as fn(&mut VouchRequest)),
        ("ML-DSA-65 key", |r| {
            r.pq_public_key = crate::tee::EnclaveKey::generate().pq_public_key().to_base64();
        }),
        ("candidate", |r| r.candidate = AccountId([0x98; 20])),
        ("TLS key", |r| r.tls_public_key_sha256 = B256::repeat_byte(0x67)),
        ("config", |r| r.config_sha256 = B256::repeat_byte(0xc2)),
        ("nonce", |r| r.nonce += 1),
        ("expiry", |r| r.expiry -= 1),
    ];
    for (field, change) in changes {
        let mut changed = request.clone();
        change(&mut changed);
        let err = answer(&changed, &voucher(&trusted, &chain, Some(&signer), None)).await.unwrap_err();
        assert!(format!("{err:#}").contains("binds other data"), "a changed {field}: {err:#}");
    }
}

#[tokio::test]
async fn a_quote_proving_another_measurement_than_the_request_names_is_refused() {
    let (chain, signer) = operated();
    let keys = fresh_in(&scratch_dir("vouch-measurement")).await;
    // The quote binds report data naming `LAUNCH`, from a platform that measures another release.
    let tls = keys.tls_public_key_sha256();
    let key = (keys.address(), keys.pq_public_key().key_id());
    let bound = report_data(&DOMAIN, CANDIDATE, key, &tls, &release(), 7, NOW + 1800);
    let other = Platform { launch_digest: [0x12; 48], policy: 0, tcb: 0 };
    let evidence = evidence::produce(&QUOTING, &MockAttestor, &other, bound).await.unwrap();
    let request = VouchRequest {
        evidence,
        ..quoted((&QUOTING, &MockAttestor, None), &keys, &DOMAIN, CANDIDATE, (7, NOW + 1800)).await.unwrap()
    };
    let trusted = trusted();
    let err = answer(&request, &voucher(&trusted, &chain, Some(&signer), None)).await.unwrap_err();
    assert!(format!("{err:#}").contains("proves measurement"), "{err:#}");
}

#[tokio::test]
async fn a_release_other_than_the_registered_and_approved_one_is_refused() {
    let trusted = trusted();
    let (_, request) = requested("vouch-release", NOW + 1800).await;
    for (case, register, expected) in [
        ("another release", Some(([0x0e; 32], true)), "registered release"),
        ("an unapproved release", Some((release().id(), false)), "has not approved"),
        ("an unregistered candidate", None, "is not registered"),
    ] {
        let chain = FakeChain::new();
        let signer = EnclaveKey::generate();
        chain.set(|chain| chain.signer = Address::from(signer.address()));
        if let Some((registered, approved)) = register {
            chain.register(CANDIDATE, registered, approved);
        }
        let err = answer(&request, &voucher(&trusted, &chain, Some(&signer), None)).await.unwrap_err();
        assert!(format!("{err:#}").contains(expected), "{case}: {err:#}");
    }
}

#[tokio::test]
async fn an_expired_or_over_long_vouch_is_refused_and_the_bounds_are_inclusive_within() {
    let (chain, signer) = operated();
    let trusted = trusted();
    let hour = MAX_VOUCH_LIFETIME.as_secs();
    for (expiry, vouches) in
        [(NOW - 1, false), (NOW, false), (NOW + 1, true), (NOW + hour, true), (NOW + hour + 1, false)]
    {
        let (_, request) = requested("vouch-expiry", expiry).await;
        let answered = answer(&request, &voucher(&trusted, &chain, Some(&signer), None)).await;
        assert_eq!(answered.is_ok(), vouches, "expiry {} s past now: {answered:?}", expiry as i64 - NOW as i64);
    }
    // Without a trusted time sample nothing is vouched for.
    let (_, request) = requested("vouch-no-time", NOW + 1800).await;
    let unsampled = TrustedClock::new(Arc::new(TestClock::at(NOW_MS)), watch::channel(None).1, Duration::from_secs(1));
    let err = answer(&request, &voucher(&unsampled, &chain, Some(&signer), None)).await.unwrap_err();
    assert!(format!("{err:#}").contains("no trusted time"), "{err:#}");
}

#[tokio::test]
async fn a_vouch_that_does_not_recover_to_its_voucher_does_not_register() {
    let (chain, signer) = operated();
    let (_, request) = requested("vouch-recover", NOW + 1800).await;
    let trusted = trusted();
    let reply = answer(&request, &voucher(&trusted, &chain, Some(&signer), None)).await.unwrap();
    let claimed = VouchReply { voucher: AccountId([0x51; 20]), ..reply.clone() };
    assert!(StandbyRegistration::new(&DOMAIN, &request, &claimed).is_err(), "a misattributed vouch registered");
    let elsewhere = StandbyDomain { schedule: REGISTRY, ..DOMAIN };
    assert!(StandbyRegistration::new(&elsewhere, &request, &reply).is_err(), "another schedule's vouch registered");
}

/// Neither half of a vouch carries over to another pairing: its ML-DSA-65 half missing, altered, another key's or
/// claimed under another key, or the vouch read for the standby key paired with another ML-DSA-65 key, registers
/// nothing.
#[tokio::test]
async fn a_vouch_registers_only_with_both_halves_over_the_requested_pair() {
    let (chain, signer) = operated();
    let (_, request) = requested("vouch-pair", NOW + 1800).await;
    let trusted = trusted();
    let reply = answer(&request, &voucher(&trusted, &chain, Some(&signer), None)).await.unwrap();
    let other = EnclaveKey::generate();
    let mut altered = engine_wire::decode_pq_signature(&reply.pq_vouch).unwrap();
    altered[0] ^= 1;
    let changes = [
        ("missing", VouchReply { pq_vouch: String::new(), ..reply.clone() }),
        ("altered", VouchReply { pq_vouch: engine_wire::encode_pq_signature(&altered), ..reply.clone() }),
        ("another key's", VouchReply { pq_vouch: other.sign_pq([0x5a; 32]).unwrap(), ..reply.clone() }),
        ("under another key", VouchReply { voucher_pq_public_key: other.pq_public_key().to_base64(), ..reply.clone() }),
    ];
    for (case, changed) in changes {
        assert!(StandbyRegistration::new(&DOMAIN, &request, &changed).is_err(), "an ML-DSA-65 half {case} registered");
    }
    let repaired = VouchRequest { pq_public_key: other.pq_public_key().to_base64(), ..request.clone() };
    assert!(
        StandbyRegistration::new(&DOMAIN, &repaired, &reply).is_err(),
        "a vouch registered the key paired with another ML-DSA-65 key"
    );
    StandbyRegistration::new(&DOMAIN, &request, &reply).unwrap();
}

/// The schedule takes a vouch from the vault's signer pair or a promotable standby key pair and from no other
/// key: a member passes over any other reply, and asks again once a written one's voucher loses it.
#[tokio::test]
async fn only_the_vaults_signer_or_a_promotable_standby_key_may_vouch() {
    let (chain, signer) = operated();
    let may = |address: AccountId, pq_key_id: B256| {
        let chain = &chain;
        let voucher = crate::tee::SignerPair { address, pq_key_id };
        async move { super::chain::may_vouch(&chain.latest().await.unwrap(), &DOMAIN, voucher).await.unwrap() }
    };
    let (standby, other) = (AccountId([0x55; 20]), AccountId([0x66; 20]));
    let (signer_pq, standby_pq) = (B256::repeat_byte(0x5b), B256::repeat_byte(0x5c));
    assert!(may(AccountId(signer.address()), signer_pq).await, "the vault's signer pair");
    assert!(!may(AccountId(signer.address()), standby_pq).await, "the vault's signer under another ML-DSA-65 key");
    assert!(!may(standby, standby_pq).await, "an unlisted standby key");
    chain.list_pair(AccountId([0x98; 20]), standby, standby_pq);
    assert!(may(standby, standby_pq).await, "a promotable standby key pair");
    assert!(!may(standby, signer_pq).await, "a promotable standby key under another ML-DSA-65 key");
    assert!(!may(other, standby_pq).await, "a key the schedule never took");
    assert!(!may(AccountId([0; 20]), B256::ZERO).await, "no voucher");
    chain.set(|chain| chain.promotable.clear());
    assert!(!may(standby, standby_pq).await, "a standby key its release move voided");
}

#[test]
fn a_peer_runs_under_the_same_policy() {
    let own = Platform { launch_digest: LAUNCH, policy: 0x30000, tcb: (8u64 << 56) | (8 << 48) | 3 };
    let peer = |policy| Peer { launch_digest: LAUNCH, policy };
    same_policy(&own, &peer(0x30000)).unwrap();
    let err = same_policy(&own, &peer(0x30000 | 1 << 19)).unwrap_err();
    assert!(err.to_string().contains("guest policy"), "a debug policy passed: {err:#}");
}

// ── Helpers ──

/// Trusted time at exactly `NOW_MS`.
fn trusted() -> TrustedClock {
    let clock = TestClock::at(NOW_MS);
    let sample = Sample { at: clock.instant(), earliest_ms: NOW_MS, latest_ms: NOW_MS };
    TrustedClock::new(Arc::new(clock), watch::channel(Some(sample)).1, Duration::from_secs(1))
}

/// A mock enclave at `LAUNCH` answering on `chain` with `signer` and `standby`.
fn voucher<'a>(
    trusted: &'a TrustedClock,
    chain: &'a FakeChain,
    signer: Option<&'a EnclaveKey>,
    standby: Option<&'a StandbyKeys>,
) -> Voucher<'a, FakeChain> {
    let platform = Platform { launch_digest: LAUNCH, policy: 0, tcb: 0 };
    Voucher { provider: TeeProvider::Mock, cpu_models: &[], platform, trusted, chain, domain: DOMAIN, signer, standby }
}

/// A chain registering `CANDIDATE` on the tests' release, approved.
fn registered() -> FakeChain {
    let chain = FakeChain::new();
    chain.register(CANDIDATE, release().id(), true);
    chain
}

/// `registered`, with the vault naming the key it returns as its signer.
fn operated() -> (FakeChain, EnclaveKey) {
    let (chain, signer) = (registered(), EnclaveKey::generate());
    chain.set(|chain| chain.signer = Address::from(signer.address()));
    (chain, signer)
}

/// New standby keys for `CANDIDATE` in a scratch directory named `name`, and a request for a vouch
/// for them expiring at `expiry`.
async fn requested(name: &str, expiry: u64) -> (StandbyKeys, VouchRequest) {
    let keys = fresh_in(&scratch_dir(name)).await;
    let request = quoted((&QUOTING, &MockAttestor, None), &keys, &DOMAIN, CANDIDATE, (7, expiry)).await.unwrap();
    (keys, request)
}
