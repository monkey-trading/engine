//! MONKEY staking and USDC distributions dev scenario on a local Anvil: staking through the real
//! Staking contract, mirrored into the real sequencer, distributions at epoch ends above and below
//! the liquidity floor, USDC claims against posted checkpoint roots, unstaking through the
//! cooldown, and a restart across an epoch boundary. The log counts each mirrored input against
//! the contract that emitted it (`inputs`).

pub(crate) mod access;
mod claims;
mod funding;
mod inputs;
mod scenario;

use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolError};
use axum::body::{Body, to_bytes};
use axum::http::{Request as HttpRequest, StatusCode};
use engine_core::Engine;
use engine_core::Fixed;
use engine_core::access::{EligibilityClass, EligibilityRequest};
use engine_core::auth::RequestAuth;
use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest};
use engine_core::eip712;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::event::Event;
use engine_core::price::SourceQuote;
use engine_core::staking::UsdcUnits;
use engine_core::types::{AccountId, Millis, Side};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::sleep;
use tower::ServiceExt;

use crate::clock::Clock;
use crate::sequencer::{Request, replay_path};
use crate::test_support::{sample_around, sources_of};

use scenario::Scenario;

/// Tue 20 Oct 2026 14:00 UTC: where the scenario's clock starts, with emission period 0 and
/// staking epoch 0.
const NOW: Millis = 1_792_504_800_000;
/// The period budget, 1,000 MONKEY: a development value, not an approved production parameter.
const DEV_PERIOD_BUDGET: u128 = 1_000_000_000_000_000_000_000;
/// One staking epoch, half an hour; an emission period is ten minutes.
const EPOCH_MS: Millis = 30 * 60_000;
/// The unstake cooldown, a day.
const COOLDOWN_MS: Millis = 86_400_000;
/// The timelock's delay, two days, which the minter's `setVault` waits out before anything is staked. Anvil's genesis
/// is that long before `NOW`, so the chain's clock reaches the scenario's as the wait ends.
const TIMELOCK_DELAY_SECS: u64 = 172_800;
const COOLDOWN_SECS: u64 = (COOLDOWN_MS / 1000) as u64;
/// The house liquidity floor, backed by a canonical 10m USDC Vault deposit.
const FLOOR: Fixed = Fixed::from_int(10_000_000);
/// Commands between checkpoints.
const CHECKPOINT_EVERY: u64 = 10;

sol! {
    function claimEmissions(address account, uint256 entitled, uint64 checkpointSeq, bytes32[] siblings) external returns (uint256);
    function claimDistribution(address account, uint256 entitled, uint64 checkpointSeq, bytes32[] siblings) external returns (uint256);
    function approve(address spender, uint256 amount) external returns (bool);
    function mint(address to, uint256 amount) external;
    function stake(uint256 amount) external;
    function startUnstake(uint256 amount) external;
    function completeUnstake() external;
    function monkey() external view returns (address);
    function balanceOf(address account) external view returns (uint256);
    function latestSeq() external view returns (uint64);
    function latestRoot() external view returns (bytes32);
    function distributionsPaid() external view returns (uint256);
    error NothingToClaim(uint256 entitled, uint256 claimed);
    error ChallengeWindowOpen(uint64 seq, uint256 payableFrom);
}

#[tokio::test]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-monkey-staking.sh runs it"]
async fn dev_scenario_staking_pays_stakers_above_the_floor_and_nothing_below_it() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let mut s = Scenario::start().await;
    let schedule = EmissionSchedule { start_ms: NOW, period_budget: TokenUnits(DEV_PERIOD_BUDGET) };
    let (status, events) = s.post("/v1/admin", s.signed(AdminCommand::InitEmissions(schedule))).await;
    assert_eq!((status, events.as_array().unwrap().last()), (StatusCode::OK, Some(&json!({"type": "admin_applied"}))));
    for staker in s.stakers {
        s.onboard(staker).await;
    }

    // 1. Losses of $100 and $300 share the emission period's budget 25% and 75%. With the spreads the
    //    trades pay, 39.98 a BTC (BTC's 2bp first band on the $100,000 open and the $99,900 close),
    //    the stakers lose 139.98 and 419.94, which put house NAV 559.92 above the 10m floor for the
    //    staking epoch that ends half an hour in.
    s.losses(&[(s.stakers[0], "1"), (s.stakers[1], "3")], "100000", "99900").await;
    s.advance_to(NOW + 600_000).await;
    s.submit(Command::Tick).await;
    let quarter = DEV_PERIOD_BUDGET / 4;
    for (staker, entitled) in [(s.stakers[0], quarter), (s.stakers[1], 3 * quarter)] {
        assert_eq!(s.claim_emissions(staker).await, U256::from(entitled));
    }

    // 2. Both stakers stake everything through the Staking contract; each Staked event mirrors
    //    into the engine under its own chain reference, the next in the contract's count.
    for staker in s.stakers {
        let address = Address::from(staker.0);
        let amount = s.monkey_balance(staker).await;
        s.send_tx(address, s.monkey, approveCall { spender: s.staking, amount: U256::MAX }.abi_encode()).await;
        let receipt = s.transact(address, s.staking, stakeCall { amount }.abi_encode()).await;
        s.mirror_stake(receipt, staker, TokenUnits(amount.to())).await;
    }
    assert_eq!(s.staked(s.stakers[0]).await, TokenUnits(quarter));
    assert_eq!(s.staked(s.stakers[1]).await, TokenUnits(3 * quarter));
    // The mirror completes its scan past both stakes.
    s.mirror_progress().await;

    // 3. A restart across the epoch boundary, the mirror's scan past it, and the first tick closes epoch 0:
    //    the 559.92 USDC above the floor pays the stakers 25/75, and house cash falls by the allocated total. The
    //    node's checkpoints post before it stops, as the chain's clock then moves past their stamps' tolerance.
    s.checkpoint_posted().await;
    s.stop().await;
    s.advance_to(NOW + EPOCH_MS).await;
    s.start_node().await;
    s.mirror_progress().await;
    let events = s.submit(Command::Tick).await;
    assert_eq!(s.distribution(s.stakers[0]).await, UsdcUnits(139_980_000), "{events:?}");
    assert_eq!(s.distribution(s.stakers[1]).await, UsdcUnits(419_940_000), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { epoch: 0, allocated, excess, .. }
        if *allocated == UsdcUnits(559_920_000) && *excess == UsdcUnits(559_920_000))));
    let replayed = replay_path(&s.dir).expect("the log replays with every checkpoint signature");
    assert_eq!(replayed.engine.staking(), s.staking_state().await.as_ref());
    assert_eq!(replayed.engine.staked_balances(), &s.staked_balances().await);

    // 4. Each staker reads a proof, which the vault refuses until its checkpoint's challenge window has passed;
    //    two later checkpoints post, and the proof still pays its USDC, relayed by another account; the same
    //    proof, and the newest one, then pay nothing, and the vault's balance plus what it paid still equals the
    //    ledger.
    for (staker, units) in [(s.stakers[0], 139_980_000u64), (s.stakers[1], 419_940_000)] {
        let proof = s.just_posted_distribution_proof(staker).await;
        assert_eq!(s.refused_distribution_proof(&proof).await, ChallengeWindowOpen::SELECTOR);
        s.later_checkpoint().await;
        s.later_checkpoint().await;
        assert!(s.view(s.vault, latestSeqCall {}).await > proof.seq);
        s.past_window(proof.seq).await;
        assert_eq!(s.claim_distribution_proof(&proof).await, U256::from(units));
        assert_eq!(s.refused_distribution_proof(&proof).await, NothingToClaim::SELECTOR);
        assert_eq!(s.refused_distribution_claim(staker).await, NothingToClaim::SELECTOR);
    }
    assert_eq!(s.usdc_balance(s.vault).await + s.view(s.vault, distributionsPaidCall {}).await, s.liabilities());

    // 5. Epoch 1: the house loses more than it earns, so NAV ends below the floor and nothing is
    //    distributed.
    s.losses(&[(s.stakers[0], "1")], "100000", "99600").await;
    // A winning short sells high and buys back low; the house pays the 900 win, less the 40.18 its
    // spreads pay and the 10% profit fee on the 859.82 it realises.
    s.wins(&[(s.stakers[1], "1")], "100900", "100000").await;
    assert!(s.house_nav().await < FLOOR);
    let events = s.next_epoch().await;
    assert!(events.iter().any(|e| matches!(e, Event::DistributionEpochClosed { epoch: 1, allocated, .. }
        if *allocated == UsdcUnits(0))));
    assert_eq!(s.distribution(s.stakers[0]).await, UsdcUnits(139_980_000));
    assert_eq!(s.distribution(s.stakers[1]).await, UsdcUnits(419_940_000));

    // 6. Unstaking waits out the cooldown: the stake only leaves the engine's snapshot once the
    //    UnstakeCompleted event mirrors. The cooldown takes the chain's clock a day past the scenario's, past the
    //    checkpoint store's tolerance of the node's stamps, so it comes last.
    let unstaking = quarter / 2;
    s.send_tx(
        Address::from(s.stakers[0].0),
        s.staking,
        startUnstakeCall { amount: U256::from(unstaking) }.abi_encode(),
    )
    .await;
    s.local_rpc("evm_increaseTime", serde_json::json!([COOLDOWN_SECS])).await;
    s.local_rpc("anvil_mine", serde_json::json!(["0x1"])).await;
    let receipt = s.transact(Address::from(s.stakers[0].0), s.staking, completeUnstakeCall {}.abi_encode()).await;
    assert_eq!(s.monkey_balance(s.stakers[0]).await, U256::from(quarter / 2));
    assert_eq!(s.staked(s.stakers[0]).await, TokenUnits(quarter), "the stake persists through the cooldown");
    s.mirror_unstake(receipt, s.stakers[0], TokenUnits(unstaking)).await;
    assert_eq!(s.staked(s.stakers[0]).await, TokenUnits(quarter / 2));
    // The scan completes past the unstake, a day on, as the custody watcher's would. Each counter then holds its
    // contract's count and running hash at its frontier: three deposits, and two stakes and the unstake.
    s.mirror_progress_unposted().await;
    assert_eq!(s.assert_counted().await, (3, 3));
    s.stop().await;

    // 7. `engine replay --micro-steps` runs every command again unit by unit, each epoch close one account a unit for
    //    the reserves and one staker a unit for the stakes' sum and the credits, to its events, digest and roots.
    crate::micro_steps::replay_scenario(&s.dir).expect("every command replays unit by unit");
}

impl Scenario {
    /// Funds first, declares signed eligibility through the API, then retries the pending funding.
    async fn onboard(&mut self, account: AccountId) {
        let receipt = self.fund(Some(account), Fixed::from_int(1_000_000)).await;
        let key = access::client_key(account);
        let nonce = self.query(move |engine| engine.next_request_nonce(account)).await;
        let expires_at = self.clock.now_ms() + 60_000;
        let class = EligibilityClass::Professional;
        let hash = eip712::eligibility_hash(
            &eip712::domain(self.operator.chain_id, self.operator.vault),
            account,
            class,
            nonce,
            expires_at,
        );
        let declaration = EligibilityRequest {
            account,
            class,
            auth: RequestAuth { nonce, expires_at, signature: eip712::sign(&key, &hash), pq: None },
        };
        let (status, events) = self.post("/v1/eligibility", json!(declaration)).await;
        assert_eq!(status, StatusCode::OK, "{events}");
        assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "eligibility_attested"), "{events}");
        let mut after = None;
        crate::custody::pending::retry_batch(Some(&self.access.client), &self.node().state.tx, &mut after, true)
            .await
            .unwrap();
        assert_eq!(self.query(move |engine| engine.accounts()[&account].balance).await, Fixed::from_int(1_000_000));
        self.finalize_funding(&receipt).await;
    }

    /// Moves the clock to `ts`, and trusted time and the chain's clock with it, once a running node's checkpoints are
    /// posted: the store takes none stamped more than its tolerance before the block's time.
    async fn advance_to(&self, ts: Millis) {
        if self.node.is_some() {
            self.checkpoint_posted().await;
        }
        self.move_clock(ts).await;
    }

    /// Moves the clock to `ts`, and trusted time and the chain's clock with it.
    async fn move_clock(&self, ts: Millis) {
        let by = u64::try_from(ts - self.clock.now_ms()).expect("time only moves forward");
        self.clock.advance(std::time::Duration::from_millis(by));
        crate::test_support::follow_clock(&self.provider, ts).await;
        if let Some(node) = &self.node {
            node.state.tx.send(Request::TimeSample(sample_around(self.clock.as_ref()))).await.unwrap();
        }
    }

    /// Ticks at the end of the open epoch, once the mirror's scan has passed it, closing it, and returns the tick's
    /// events.
    async fn next_epoch(&self) -> Vec<Event> {
        let open = self.staking_state().await.expect("initialised").epoch;
        self.advance_to(self.genesis.staking.expect("the genesis stakes").epoch_end(open)).await;
        self.mirror_progress().await;
        self.submit(Command::Tick).await
    }

    /// Each account buys its quantity of BTC at `from` and sells it at `to` through the API.
    async fn losses(&self, trades: &[(AccountId, &str)], from: &str, to: &str) {
        self.round_trips(trades, from, to, Side::Buy, Side::Sell).await;
    }

    /// Each account sells its quantity of BTC at `from` and buys it back at `to`, winning the
    /// difference.
    async fn wins(&self, trades: &[(AccountId, &str)], from: &str, to: &str) {
        self.round_trips(trades, from, to, Side::Sell, Side::Buy).await;
    }

    async fn round_trips(&self, trades: &[(AccountId, &str)], from: &str, to: &str, open: Side, close: Side) {
        for (mid, side) in [(from, open), (to, close)] {
            let ts = self.clock.now_ms();
            let quotes = sources_of(1).map(|source| SourceQuote {
                source: source.into(),
                mid: mid.parse().unwrap(),
                ts,
                contract: None,
            });
            self.submit(Command::Prices { market: 1, quotes: quotes.to_vec() }).await;
            for (account, qty) in trades {
                let mut order = OrderRequest {
                    account: *account,
                    client_id: 1,
                    market: 1,
                    side,
                    qty: qty.parse().unwrap(),
                    kind: OrderKind::Market { quoted: mid.parse().unwrap(), max_slippage_bps: None },
                    reduce_only: false,
                    auth: None,
                    take_profit: None,
                    stop_loss: None,
                    trail_bps: None,
                    guaranteed_stop: false,
                };
                let key = access::client_key(*account);
                let account = *account;
                let nonce = self.query(move |engine| engine.next_request_nonce(account)).await;
                let expires_at = self.clock.now_ms() + 60_000;
                let hash = eip712::order_hash(
                    &eip712::domain(self.operator.chain_id, self.operator.vault),
                    &order,
                    nonce,
                    expires_at,
                );
                order.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&key, &hash), pq: None });
                let (status, events) = self.post("/v1/orders", serde_json::to_value(order).unwrap()).await;
                assert!(status == StatusCode::OK && events.to_string().contains("\"fill\""), "{events}");
            }
        }
    }

    /// Ticks until a checkpoint follows the last command, then waits for the vault to post it.
    async fn checkpoint_posted(&self) {
        // A recovered node waits for real collateral validation before signing another root.
        let mut reconciled = self.node().reconciled.clone();
        crate::test_support::wait_for("collateral reconciliation to complete", reconciled.wait_for(|checked| *checked))
            .await
            .expect("the checkpoint worker remains available");
        while (self.query(|e| e.last_seq().unwrap()).await + 1) % CHECKPOINT_EVERY != 0 {
            self.submit(Command::Tick).await;
        }
        let last = self.query(|e| e.last_seq().unwrap()).await;
        crate::test_support::wait_for("the checkpoint worker to post the checkpoint on chain", async {
            while self.view(self.vault, latestSeqCall {}).await != last {
                sleep(std::time::Duration::from_millis(40)).await;
            }
        })
        .await;
    }

    /// `command` signed by the dev operator key with the operator's next nonce, as `engine admin`
    /// posts it.
    fn signed(&self, command: AdminCommand) -> Value {
        let key = k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap();
        serde_json::to_value(crate::admin::sign(&key, &self.operator, command, 0, NOW + 60_000)).unwrap()
    }

    /// Sequences `cmd` and returns its events.
    async fn submit(&self, cmd: Command) -> Vec<Event> {
        let (reply, rx) = oneshot::channel();
        self.node().state.tx.send(Request::Submit { cmd, reply: Some(reply) }).await.unwrap();
        crate::test_support::wait_for("the sequencer to answer a submission", rx)
            .await
            .expect("trusted time admits the command")
    }

    /// Reads the engine between batches.
    async fn query<T: Send + 'static>(&self, read: impl FnOnce(&Engine) -> T + Send + 'static) -> T {
        let (reply, rx) = oneshot::channel();
        let query = Box::new(move |e: &Engine| {
            let _ = reply.send(read(e));
        });
        self.node().state.tx.send(Request::Query(query)).await.unwrap();
        rx.await.unwrap()
    }

    /// The status and JSON body of a POST of `body` to `path`.
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let request =
            HttpRequest::post(path).header("content-type", "application/json").body(Body::from(body.to_string()));
        self.send(request.unwrap()).await
    }

    /// The status and JSON body of a GET of `path`.
    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.send(HttpRequest::get(path).body(Body::empty()).unwrap()).await
    }

    /// Serves one request and reads its JSON response.
    async fn send(&self, request: HttpRequest<Body>) -> (StatusCode, Value) {
        let response = self.node().app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|error| panic!("{status}: body {:?}: {error}", String::from_utf8_lossy(&bytes)));
        (status, body)
    }
}
