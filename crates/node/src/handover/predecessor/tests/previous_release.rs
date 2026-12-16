//! What this release sends a node on the release before, read under a frozen copy of that release's shapes, which
//! refuse any field they do not know: while no ML-DSA-65 key is in use, the holder's challenge, a successor's
//! admission, a secrets bundle delivered or moved, and an admin request each read, and their signatures recover as
//! the release before recovers them; once a key is in use, each that carries it does not.

use super::*;

use alloy::sol_types::SolStruct;
use engine_core::auth::Operator;
use engine_core::command::AdminCommand;
use engine_core::eip712::{self, B256, Signature};

use super::assignment::listener_over;
use super::requester::standby_of;
use crate::admin::ledger::tests::StandIn;
use crate::admin::ledger::{DEFAULT_PATH, Ledger};
use crate::admin::{AdminSigner, PqKey};
use crate::handover::admission::Admission;
use crate::handover::predecessor::asks_admission_pq;
use crate::handover::receive;
use crate::secrets::SignedBundle;
use crate::secrets::tests::{domain_of, full, operator_key};

/// The release before's shapes of what this release changed, as it parses them.
mod previous {
    use std::collections::BTreeMap;

    use alloy::sol;
    use engine_core::eip712::{B256, Signature};
    use engine_core::types::{AccountId, Millis};
    use serde::Deserialize;

    /// The holder's challenge.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code, reason = "read as the release before reads it")]
    pub(super) struct Challenge {
        pub nonce: String,
        #[serde(default)]
        pub standby: bool,
        #[serde(default)]
        pub kem: Option<u16>,
        #[serde(default)]
        pub key_set: Option<u32>,
        #[serde(default)]
        pub signatures: Option<u32>,
    }

    /// A successor's admission, as the operator signs it and the successor sends it.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct Admission {
        pub key: AccountId,
        #[serde(default)]
        pub pq_key_id: Option<B256>,
        pub release: B256,
        pub signature: Signature,
    }

    sol! {
        /// What the release before's holder recovers an admission's signer over.
        struct HandoverAdmission {
            address key;
            bytes32 pqKeyId;
            bytes32 release;
        }
    }

    /// A secrets bundle, as it is delivered, sealed and moved.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct SignedBundle {
        #[expect(dead_code, reason = "read as the release before reads it")]
        pub bundle: Bundle,
        pub signature: String,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code, reason = "read as the release before reads it")]
    pub(super) struct Bundle {
        pub version: u64,
        pub secrets: BTreeMap<String, String>,
    }

    /// An admin request, with the one command these tests sign.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct AdminRequest {
        pub command: AdminCommand,
        pub auth: RequestAuth,
    }

    /// The release before's commands take no `deny_unknown_fields`: it reads a field it does not know as absent.
    #[derive(Debug, Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case")]
    pub(super) enum AdminCommand {
        RotateOperator { address: AccountId },
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct RequestAuth {
        pub nonce: u64,
        pub expires_at: Millis,
        pub signature: Signature,
    }
}

/// A holder whose config names no ML-DSA-65 key sends a challenge the release before's successor reads, so a rollback
/// with `--predecessor`, or a turn's member on the release before, can take the keys; one whose config names the key,
/// or an operator registry, which names one beside every admin key, asks for an admission's ML-DSA-65 half, which that
/// successor cannot read.
#[tokio::test]
async fn a_holder_whose_config_names_no_ml_dsa_key_sends_a_challenge_the_release_before_reads() {
    let exchange = Exchange::start("previous-release-challenge").await;
    let mut classical = dev_config();
    classical.operator.pq_public_key = None;
    let anvil = std::fs::read_to_string(crate::test_support::ANVIL_CONFIG).unwrap();
    let registry: crate::config::NodeConfig = toml::from_str(&format!(
        "{anvil}\n[custody.evm.staking]\ncontract = '0x{}'\ncursor_path = 'staking.json'\n[custody.evm.staking.registry]\n\
         contract = '0x{}'\n",
        "33".repeat(20),
        "44".repeat(20)
    ))
    .unwrap();
    assert_eq!(registry.operator().unwrap().pq_key_id, None, "anvil.toml names no ML-DSA-65 key");
    let cases = [
        ("no ML-DSA-65 key", classical, true),
        ("the operator's ML-DSA-65 key", dev_config(), false),
        ("an operator registry", registry, false),
    ];
    for (what, cfg, read) in cases {
        let (mut listener, _drains) = listener_over(&exchange, exchange.store.clone(), None).await;
        listener.admission_pq = asks_admission_pq(&cfg).unwrap();
        let address = listener.listener.local_addr().unwrap();
        let run = tokio::spawn(listener.run());
        let mut stream = TcpStream::connect(address).await.unwrap();
        let challenge = receive::<previous::Challenge>(&mut stream).await;
        assert_eq!(challenge.is_ok(), read, "a config naming {what}: {challenge:?}");
        run.abort();
    }
}

/// An admission signed with no ML-DSA-65 key, or one with both halves sent to a holder that asks for none, reads as
/// the release before's holder reads it, and recovers its signer as that holder does; one carrying its ML-DSA-65 half
/// does not read.
#[tokio::test]
async fn an_admission_with_no_ml_dsa_half_reads_and_recovers_as_the_release_before_reads_it() {
    let exchange = Exchange::start("previous-release-admission").await;
    let (domain, release) = (exchange.domain(), exchange.upgrade().id());
    let key = operator_key();
    let signer = AdminSigner::from_key(key.clone(), None);
    let classical =
        Admission::sign_with(&signer, domain, standby_of(&exchange.requesting.keys), release).await.unwrap();
    assert_eq!(classical.pq, None, "a key file with no ML-DSA-65 key signs the ECDSA half alone");
    let hybrid = exchange.admission(&key);
    let cases = [
        ("signed with no ML-DSA-65 key", classical, true),
        ("both halves, to a holder asking for none", hybrid.clone().for_holder(false), true),
        ("both halves", hybrid.for_holder(true), false),
    ];
    let deployment = eip712::domain(domain.chain_id, domain.vault);
    for (what, admission, read) in cases {
        let json = serde_json::to_string(&admission).unwrap();
        let parsed = serde_json::from_str::<previous::Admission>(&json);
        assert_eq!(parsed.is_ok(), read, "{what}: {json}");
        let Ok(parsed) = parsed else { continue };
        let pq_key_id = parsed.pq_key_id.expect("an admission names the standby key's ML-DSA-65 key");
        let typed =
            previous::HandoverAdmission { key: parsed.key.0.into(), pqKeyId: pq_key_id, release: parsed.release };
        let digest = typed.eip712_signing_hash(&deployment);
        assert_eq!(eip712::recover(&digest, &parsed.signature), Some(eip712::address(key.verifying_key())), "{what}");
    }
}

/// A bundle a key file with no ML-DSA-65 key signs reads as the release before reads it, delivered or moved, and
/// recovers the operator over the digest that release checks; this release takes it from an operator with no
/// ML-DSA-65 key id alone. A bundle signed with both halves, or on a Ledger, which signs typed data, does not read.
#[tokio::test]
async fn a_bundle_signed_with_no_ml_dsa_key_reads_as_the_release_before_reads_it_delivered_or_moved() {
    let domain = domain_of(&crate::secrets::tests::config("previous-release-bundle"));
    let key = operator_key();
    let address = eip712::address(key.verifying_key());
    let operator = Operator { address, chain_id: domain.chain_id, vault: domain.vault, pq_key_id: None };
    let classical = full(1, "a").sign_with(domain, &AdminSigner::from_key(key.clone(), None)).await.unwrap();
    // The holder seals what it took and moves what it unseals.
    let moved = SignedBundle::from_bytes(&classical.to_bytes().unwrap()).unwrap().to_bytes().unwrap();
    for (what, bytes) in [("delivered", classical.to_bytes().unwrap()), ("moved", moved)] {
        let parsed = serde_json::from_slice::<previous::SignedBundle>(&bytes).unwrap_or_else(|e| panic!("{what}: {e}"));
        let signature: Signature = parsed.signature.parse().unwrap();
        assert_eq!(eip712::recover(&full(1, "a").digest(domain), &signature), Some(address), "{what}");
    }
    classical.check_signed_by(domain, &operator).expect("an operator with no ML-DSA-65 key id");
    let recorded = Operator { pq_key_id: Some(PqKey::twin(&key).public_key().key_id()), ..operator };
    assert!(classical.check_signed_by(domain, &recorded).is_err(), "an operator whose id the log records");

    let hybrid = full(1, "a").sign_with(domain, &AdminSigner::from_key(key.clone(), Some(PqKey::twin(&key)))).await;
    let ledger = Ledger::open(Box::new(StandIn::new(key.clone())), DEFAULT_PATH.parse().unwrap()).await.unwrap();
    let on_ledger = full(1, "a").sign_with(domain, &AdminSigner::from_ledger(ledger, None)).await;
    for (what, signed) in [("both halves", hybrid.unwrap()), ("on a Ledger", on_ledger.unwrap())] {
        let bytes = signed.to_bytes().unwrap();
        assert!(serde_json::from_slice::<previous::SignedBundle>(&bytes).is_err(), "{what} read as before");
        signed.check_signed_by(domain, &operator).unwrap_or_else(|e| panic!("{what}: {e:#}"));
    }
}

/// `engine admin` signs with the ECDSA half alone for a log recording no ML-DSA-65 key id, as a node on the release
/// before answers `/v1/operator`, even holding a key file, and the request reads as that release reads it, its signature
/// recovering the operator over the command as that release encodes it. One carrying the ML-DSA-65 half does not read.
/// A rotation naming an ML-DSA-65 key id reads with the id dropped, so its signature recovers another key: the node and
/// `engine admin` keep it out of a log that records no id (`api::admin`, `admin::run`).
#[tokio::test]
async fn an_admin_request_for_a_log_recording_no_ml_dsa_key_reads_as_the_release_before_reads_it() {
    let key = operator_key();
    let classical = crate::test_support::classical_dev_operator();
    let recorded = Operator { pq_key_id: Some(PqKey::twin(&key).public_key().key_id()), ..classical };
    let next = AccountId([0x55; 20]);
    let rotation = AdminCommand::RotateOperator { address: next, pq_key_id: None };
    let pair = AdminCommand::RotateOperator { address: next, pq_key_id: Some(B256::repeat_byte(7)) };
    let (plain, hybrid) =
        (AdminSigner::from_key(key.clone(), None), AdminSigner::from_key(key.clone(), Some(PqKey::twin(&key))));
    // Whether the release before reads the request, and recovers the operator from it.
    let cases = [
        ("a key file alone", plain.sign_admin(&classical, rotation.clone(), 1, 1_000).await, Some(true)),
        (
            "both key files, for a log recording no id",
            hybrid.sign_admin(&classical, rotation.clone(), 1, 1_000).await,
            Some(true),
        ),
        ("both key files, for a log recording the id", hybrid.sign_admin(&recorded, rotation, 1, 1_000).await, None),
        ("a rotation naming an ML-DSA-65 key id", plain.sign_admin(&classical, pair, 1, 1_000).await, Some(false)),
    ];
    let domain = eip712::domain(classical.chain_id, classical.vault);
    for (what, request, recovers) in cases {
        let json = serde_json::to_string(&request.unwrap()).unwrap();
        let parsed = serde_json::from_str::<previous::AdminRequest>(&json);
        assert_eq!(parsed.is_ok(), recovers.is_some(), "{what}: {json}");
        let Ok(previous::AdminRequest { command: previous::AdminCommand::RotateOperator { address }, auth }) = parsed
        else {
            continue;
        };
        let read = AdminCommand::RotateOperator { address, pq_key_id: None };
        let digest = eip712::admin_hash(&domain, &read, auth.nonce, auth.expires_at);
        let signer = eip712::recover(&digest, &auth.signature);
        assert_eq!(signer == Some(classical.address), recovers == Some(true), "{what}: recovers {signer:?}");
    }
}
