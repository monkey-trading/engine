//! The node the emissions scenario starts, stops and starts again: a sequencer recovered from the log, its
//! checkpoint worker posting to the vault, and the API in front of them.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::connect_info::MockConnectInfo;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::types::AccountId;
use governor::{Quota, clock::DefaultClock};
use tokio::sync::{broadcast, mpsc, watch};

use crate::api::{ApiState, router};
use crate::checkpoints::emissions_scenario::{CHECKPOINT_EVERY, DEV_PERIOD_BUDGET, NOW, Node, Scenario, api};
use crate::checkpoints::{CheckpointChain, CheckpointRpc, Health, Poster, View};
use crate::clock::test_clock::TestClock;
use crate::config::{FinalityTag, RateLimit};
use crate::history::{INDEX_FILE, Reader};
use crate::limits::ApiLimits;
use crate::log::{CheckpointParent, Manifest};
use crate::sequencer::{Sequencer, SequencerConfig};
use crate::tee::{AttestationBundle, MockAttestor, attest_bundle};
use crate::test_support::{dev_config, sample_around, sequencer_config};

impl Scenario {
    /// Recovers the sequencer from the log, as a node boot does: from the vault's posted checkpoint,
    /// with zero-capital genesis, the V23 rules its unsigned accounts need, and unposted checkpoints queued.
    pub(super) async fn start_node(&mut self) {
        let poster = Poster {
            chain: CheckpointRpc::new(
                &self.section,
                self.domain,
                self.usdc,
                FinalityTag::Latest,
                0,
                &self.dir,
                AccountId(self.key.address()),
            )
            .unwrap(),
            registry: None,
            domain: self.domain,
            signer: AccountId(self.key.address()),
            retry: self.section.retry_interval,
            pending_deposits_critical_after: Duration::from_secs(1),
            post_withheld: Default::default(),
            episodes: Default::default(),
            relayer_gas: None,
            struck: Default::default(),
        };
        let custody = self.custody();
        let minter_schedule = crate::custody::minter::read(&custody, self.minter).await.unwrap();
        let deployed = EmissionSchedule { start_ms: NOW, period_budget: TokenUnits(DEV_PERIOD_BUDGET) };
        assert_eq!(minter_schedule, deployed, "the minter gives back the schedule it was deployed with");
        self.outdated_minter_refused(&custody).await;
        let parent = match poster.chain.state(View::Finalized).await.unwrap().checkpoint {
            Some((seq, root)) => CheckpointParent { has_checkpoint: true, seq, root: root.parse().unwrap() },
            None => CheckpointParent::default(),
        };
        let (work_tx, work_rx) = mpsc::channel(64);
        let (stream, _) = broadcast::channel(1024);
        let (withdrawals, _) = mpsc::unbounded_channel();
        let (manifest_tx, manifest) = watch::channel(Manifest::default());
        let genesis = crate::config::Genesis { house_capital: engine_core::Fixed::ZERO, ..dev_config().genesis };
        let cfg = SequencerConfig {
            segment_commands: 1_000,
            checkpoint_every: CHECKPOINT_EVERY,
            checkpoint_parent: parent,
            checkpoints: Some(work_tx),
            vault: self.domain.vault,
            operator: self.operator,
            clock: self.clock.clone(),
            genesis: crate::sequencer::genesis_commands(&genesis),
            close_spread_ceilings: genesis.close_spread_ceilings.clone(),
            ..sequencer_config(&self.dir, manifest_tx)
        };
        let mut seq = Sequencer::recover(cfg, self.key.clone(), stream.clone(), withdrawals).unwrap();
        seq.activate_legacy_protocol().unwrap();
        if seq.needs_genesis() {
            seq.genesis(&genesis).unwrap();
        }
        seq.trust(sample_around(self.clock.as_ref())).unwrap();
        let recovery = seq.take_recovery_checkpoints();
        let (tx, rx) = mpsc::channel(1024);
        let sequencer = tokio::spawn(seq.run(rx));
        let (status_tx, status, ready) = api::status_channel(tx.clone());
        let poster = tokio::spawn(poster.run_with_recovery(work_rx, status_tx, recovery));
        let unlimited = |_: RateLimit| Quota::per_second(NonZeroU32::MAX);
        let bundle = AttestationBundle {
            enclave_address: self.key.address(),
            config_sha256: [0; 32],
            tls_public_key_sha256: [0; 32],
            encryption_key: None,
            pq_public_key: None,
        };
        let state = ApiState {
            tx,
            stream,
            attestation: Arc::new(attest_bundle(&MockAttestor, &bundle).unwrap()),
            operator: self.operator,
            payouts_enabled: true,
            clock: Arc::new(TestClock::at(NOW)),
            log_dir: self.dir.clone(),
            manifest,
            limits: Arc::new(ApiLimits::with_quota(&dev_config().api, unlimited, DefaultClock::default())),
            history: Reader::new(self.dir.join(INDEX_FILE), watch::channel(true).1),
            minter_schedule: Some(minter_schedule),
            ..crate::api::tests::api_state(false).0
        };
        let app = router(state.clone()).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
        self.node = Some(Node { app, state, sequencer, poster, status });
        let health = crate::test_support::wait_for("the worker to revalidate custody", ready).await.unwrap();
        assert_eq!(health, Health::Healthy, "the scenario starts from proven healthy collateral");
    }

    /// Stops the checkpoint worker and the sequencer, which drains and writes a final checkpoint.
    pub(super) async fn stop(&mut self) {
        let Node { app, state, sequencer, poster, status } = self.node.take().expect("the node is running");
        poster.abort();
        let _ = poster.await;
        status.abort();
        let _ = status.await;
        drop((app, state));
        sequencer.await.unwrap().unwrap();
    }
}
