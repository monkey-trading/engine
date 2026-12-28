//! The operator route, and the admin route once an election hands the key over, under `V37`.

use super::*;
use engine_core::election::RegistryElection;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::staking::StakingConfig;

/// The access-source test authority's key, which the repository publishes.
const PUBLISHED_KEY: [u8; 32] = [0x77; 32];
const CANDIDATE: &str = "0x00000000000000000000000000000000000000c1";

impl Node {
    /// `start_on` the latest protocol for the dev operator's ECDSA key alone, so `V107`, where the registry's elections,
    /// installations and turns hand over an admin address alone.
    pub(super) async fn classical(name: &str) -> Self {
        Node::start_as(name, true, &dev_config().genesis, Self::classical_operator()).await
    }

    fn classical_operator() -> Operator {
        crate::test_support::classical_operator(dev_config().operator().expect("the dev operator parses").address)
    }

    /// `classical`, with staking in the dev genesis, which registry mirrors need.
    pub(super) async fn staking(name: &str) -> Self {
        let mut genesis = dev_config().genesis;
        genesis.staking = Some(StakingConfig {
            liquidity_floor: Fixed::from_int(1_000_000),
            epoch_ms: 86_400_000,
            start_ms: NOW,
            cooldown_ms: 3 * 86_400_000,
        });
        Node::start_as(name, true, &genesis, Self::classical_operator()).await
    }

    /// Sequences the registry's rotation switch on, then its election of `admin_key` at the
    /// earliest effective time, returning that time.
    pub(super) async fn elect(&self, admin_key: AccountId) -> Millis {
        let on = Command::SwitchRotation {
            enabled: true,
            election_cancelled: false,
            block: 1,
            chain_ref: "0xon:0".into(),
            input: None,
        };
        assert_eq!(
            self.state.submit(on).await.unwrap(),
            [Event::RotationSwitched { enabled: true, election_cancelled: false }]
        );
        let effective_at = NOW + NOTICE_MS;
        let election = RegistryElection {
            epoch: 1,
            candidate: CANDIDATE.parse().unwrap(),
            admin_key,
            admin_pq_key_id: None,
            effective_at,
            block: 2,
            chain_ref: "0xelect:0".into(),
            release: None,
            input: None,
        };
        let events = self.state.submit(Command::ElectOperator(election)).await.unwrap();
        assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
        effective_at
    }

    /// Moves the node's clocks past the election's notice, and the staking mirror's finalised
    /// frontier past the registry's effective time `effective_at`.
    pub(super) async fn pass_the_notice(&mut self, effective_at: Millis) {
        self.stamps.advance(Duration::from_millis(after_the_notice() as u64 - NOW as u64));
        let sample = sample_around(self.stamps.as_ref());
        self.state.tx.send(crate::sequencer::Request::TimeSample(sample)).await.unwrap();
        self.state.clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::at(after_the_notice()));
        let frontier = Command::StakingProgress {
            block: 3,
            block_hash: alloy::primitives::B256::repeat_byte(9),
            block_time: Some(effective_at),
            named_turn: None,
        };
        let events = self.state.submit(frontier).await.unwrap();
        assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    }
}

#[tokio::test]
async fn the_operator_route_reports_the_key_its_pending_rotation_and_the_last_election() {
    let node = Node::staking("operator-route").await;
    let (status, body) = node.get("/v1/operator").await;
    let operator = format!("{}", node.state.operator.address);
    let enclave = format!("{}", node.state.signing.enclave());
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            serde_json::json!({
                "operator": operator, "pq_key_id": null, "pending_rotation": null, "rotation_enabled": false, "last_election": null,
                "rotation_set": null, "next_rotation_set": null, "turn": null, "next_turn": null, "turns": no_turns(),
                "enclave": enclave,
            })
        )
    );

    let elected = engine_core::eip712::address(SigningKey::from_slice(&[0x55; 32]).unwrap().verifying_key());
    let effective_at = node.elect(elected).await;
    let (status, body) = node.get("/v1/operator").await;
    let elected = format!("{elected}");
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            serde_json::json!({
                "operator": operator,
                "pq_key_id": null,
                "pending_rotation": { "address": elected, "effective_at": effective_at },
                "rotation_enabled": true,
                "last_election": {
                    "epoch": 1, "candidate": CANDIDATE, "admin_key": elected, "effective_at": effective_at,
                    "registry_effective_at": effective_at,
                },
                "rotation_set": null, "next_rotation_set": null, "turn": null, "next_turn": null, "turns": no_turns(),
                "enclave": enclave,
            })
        )
    );
}

#[tokio::test]
async fn the_operator_route_names_the_registrys_hostname_with_its_block_and_omits_what_is_unread() {
    let mut node = Node::staking("operator-hostname").await;
    let (feed, served) = tokio::sync::watch::channel(None);
    node.state.operator_hostname = Some(served);
    let (_, body) = node.get("/v1/operator").await;
    assert!(body.get("api_hostname").is_none(), "an unread hostname is left out: {body}");

    feed.send_replace(Some(crate::handover::hostname::RegisteredHostname {
        hostname: "registry.example".into(),
        block: 42,
        block_hash: alloy::primitives::B256::repeat_byte(0xb1),
    }));
    let (status, body) = node.get("/v1/operator").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["api_hostname"],
        serde_json::json!({
            "hostname": "registry.example", "block": 42, "block_hash": format!("{:#x}", alloy::primitives::B256::repeat_byte(0xb1)),
        })
    );

    feed.send_replace(None);
    let (_, body) = node.get("/v1/operator").await;
    assert!(body.get("api_hostname").is_none(), "a withdrawn hostname is left out: {body}");
}

/// The turn history of a log no schedule has assigned a turn in.
fn no_turns() -> serde_json::Value {
    serde_json::json!({ "records": [], "next": null, "truncated": false, "retained_from_seq": null })
}

#[tokio::test]
async fn an_elected_published_key_signs_nothing_on_a_real_enclave() {
    let published = SigningKey::from_slice(&PUBLISHED_KEY).unwrap();
    let address = engine_core::eip712::address(published.verifying_key());
    assert!(crate::config::is_published_operator(address).unwrap());
    for real in [true, false] {
        let mut node = Node::staking(if real { "elected-published" } else { "elected-published-mock" }).await;
        let effective_at = node.elect(address).await;
        node.pass_the_notice(effective_at).await;
        if real {
            let mut attestation = (*node.state.attestation).clone();
            attestation.provider = "tdx".into();
            node.state.attestation = Arc::new(attestation);
        }
        let request = sign(&published, &node.state.operator, reduce_only(Some(1)), 0, after_the_notice() + 60_000);
        let logged = node.commands();
        let (status, body) = node.post("/v1/admin", serde_json::to_value(&request).unwrap()).await;
        if real {
            assert_eq!(
                (status, body["error"].as_str()),
                (StatusCode::UNAUTHORIZED, Some("signed by a published test key"))
            );
            assert_eq!(node.commands(), logged);
        } else {
            // A mock enclave takes the published key the election named.
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                body.as_array().and_then(|events| events.last()),
                Some(&serde_json::json!({ "type": "admin_applied" }))
            );
        }
    }
}
