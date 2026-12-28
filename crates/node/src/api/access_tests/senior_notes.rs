//! The `V95` dev scenario: senior notes opened by a passed vote, held, accruing ahead of the stakers, written down
//! and redeemed, through the signed notes routes, the notes read and the account read on deterministic time. The
//! node's genesis is dev's with 1,000,000 USD of house capital, so a trader's win can take its junior equity.
//!
//! 1. The operator's `SetNoteTerms` and the node's unsigned one are refused; a vote raising k to 3 is scheduled when
//!    mirrored and applies seven days later.
//! 2. Below the liquidity floor of 1,050,000 USD only donated capital counts, the genesis's 1,000,000 USD included,
//!    so a subscription past three times it is refused; a donation of 100,000 USD takes the junior equity to the
//!    floor, from which all of it counts, an LP subscribes 1,000,000 USD and a subscription past k is refused.
//! 3. An epoch close accrues the LP's coupon before it measures the excess the stakers share.
//! 4. A trader's win larger than the junior equity writes the notes down, as the notes read and the account read
//!    show.
//! 5. A redemption queued through the API is paid after its 28-day notice at a note's value then.
//! 6. The public log replays to the same notes and root.
//! 7. `engine replay --micro-steps` replays it unit by unit to the same events, digests and roots.

use engine_core::command::{AdminCommand, NotesRequest};
use engine_core::eip712::{notes_redemption_hash, notes_subscription_hash};
use engine_core::emissions::TokenUnits;
use engine_core::governance::{GovernanceConfig, PassedProposal, command_hash};
use engine_core::notes::NoteTerms;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::staking::StakingConfig;
use engine_core::turns::{RegistryRotationSet, SetMember};
use engine_core::types::{MarketId, Millis};

use super::earned_leverage::wait;
use super::spreads::{Operator, fill_event, fund, price};
use super::sub_accounts;
use super::*;
use crate::clock::Clock;

const BTC: MarketId = 1;
const DAY_MS: Millis = 24 * 60 * 60 * 1000;
/// The vote contract the scenario records.
const VOTE: AccountId = AccountId([0x70; 20]);

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_senior_notes_open_by_vote_accrue_ahead_of_stakers_write_down_and_redeem() {
    // The notes start closed in genesis, as production's do: a 5% coupon, a 20% boost from volume tier 1, and 28- and
    // 35-day notices.
    let mut genesis = dev_config().genesis;
    genesis.house_capital = Fixed::from_int(1_000_000);
    let closed = NoteTerms {
        coupon_bps: 500,
        tier_boosts_bps: vec![0, 2_000],
        coverage_bps: 0,
        redemption_notice_ms: 28 * DAY_MS,
        cut_notice_ms: 35 * DAY_MS,
    };
    genesis.notes = Some(closed.clone());
    let node =
        Node::start_from("senior-notes-dev-scenario", true, true, false, &genesis, ProtocolVersion::LATEST).await;
    let operator = Operator::serving(&node).await;
    // The clients declare while their declarations are fresh, before the vote's week.
    let (lp, trader) = (key(0x91), key(0x92));
    let lp_account = eip712::address(lp.verifying_key());
    for client in [&lp, &trader] {
        node.onboard(client).await;
    }
    let start = node.clock.now_ms();
    let staking = StakingConfig {
        liquidity_floor: Fixed::from_int(1_050_000),
        epoch_ms: DAY_MS,
        start_ms: start,
        cooldown_ms: 3 * DAY_MS,
    };
    operator.applies(&node, AdminCommand::InitStaking(staking)).await;
    let mut block = 1;
    govern(&node, &mut block).await;

    // 1. Only a passed vote opens the notes.
    let open = NoteTerms { coverage_bps: 30_000, ..closed.clone() };
    operator.refused_at_route(&node, AdminCommand::SetNoteTerms(open.clone())).await;
    let unsigned = node.state.submit(Command::Admin(AdminCommand::SetNoteTerms(open.clone()))).await.unwrap();
    assert!(matches!(unsigned.last(), Some(Event::AdminRejected { .. })), "{unsigned:?}");
    let command = AdminCommand::SetNoteTerms(open.clone());
    let passed = PassedProposal {
        proposal: 1,
        fast: false,
        command_hash: command_hash(&command),
        command: Some(command.clone()),
        block: next(&mut block),
        chain_ref: "0xvote:1".into(),
        set: None,
        yes_weight: None,
        total_weight: None,
        command_bytes: None,
        input: None,
    };
    let events = node.state.submit(Command::PassProposal(Box::new(passed))).await.unwrap();
    assert!(matches!(events.last(), Some(Event::ProposalScheduled { proposal: 1, .. })), "{events:?}");
    wait(&node, NOTICE_MS as u64 - 1).await;
    assert_eq!(node.get("/v1/notes").await["terms"]["coverage_bps"], 0, "nothing applies before the notice runs");
    // The node sequences `ApplyProposal` before the first command once the notice has run.
    wait(&node, 1).await;
    assert_eq!(node.get("/v1/notes").await["terms"]["coverage_bps"], 30_000);
    let applied = node.entries().iter().any(|entry| match entry {
        LogEntry::Command(logged) => {
            matches!(&logged.sequenced.cmd, Command::ApplyProposal(voted) if voted.proposal == 1)
        }
        _ => false,
    });
    assert!(applied, "the vote applied through the log");
    // The epochs the vote waited through close with nothing above the floor.
    close_epochs(&node, &staking, &mut block).await;

    // 2. Below the floor only donated capital counts; a donation seeds the junior equity to the floor.
    for (client, amount) in [(&lp, 4_000_000), (&trader, 500_000)] {
        fund(&node, client, amount).await;
    }
    // The genesis's capital, credited after the notes start, is donated capital: below the floor it alone counts.
    assert_eq!(node.get("/v1/notes").await["capacity"], "3000000");
    let refused = notes(&node, &lp, "/v1/notes/subscribe", 3_000_001).await;
    assert!(rejected(&refused, "capacity"), "{refused}");
    donate(&node, 100_000).await;
    let read = node.get("/v1/notes").await;
    assert_eq!((read["junior_nav"].as_str(), read["capacity"].as_str()), (Some("1100000"), Some("3300000")), "{read}");
    let subscribed = notes(&node, &lp, "/v1/notes/subscribe", 1_000_000).await;
    assert_eq!(subscribed[0]["type"], "notes_subscribed", "{subscribed}");
    let past = notes(&node, &lp, "/v1/notes/subscribe", 2_300_001).await;
    assert!(rejected(&past, "capacity"), "{past}");
    let read = node.get("/v1/notes").await;
    assert_eq!((read["claims"].as_str(), read["junior_nav"].as_str()), (Some("1000000"), Some("1100000")), "{read}");

    // 3. The epoch's end accrues the coupon, in the first command at or after it, before the close measures the
    //    excess, which the stakers share.
    let from = node.entries().len();
    close_epochs(&node, &staking, &mut block).await;
    let events: Vec<Event> = node.entries()[from..]
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(logged) => logged.events.clone(),
            _ => None,
        })
        .flatten()
        .collect();
    let accrued = events.iter().position(|event| matches!(event, Event::NotesAccrued(_))).expect("an accrual");
    let closed_at = events.iter().position(|event| matches!(event, Event::DistributionEpochClosed { .. })).unwrap();
    assert!(accrued < closed_at, "{events:?}");
    let Event::NotesAccrued(accrual) = &events[accrued] else { unreachable!() };
    assert!(accrual.accrued.is_positive(), "{accrual:?}");
    let Event::DistributionEpochClosed { excess, .. } = &events[closed_at] else { unreachable!() };
    // The junior equity above the floor, 50,000 USD, less the coupon owed, in whole USDC.
    assert_eq!(excess.0 as i128, (Fixed::from_int(50_000) - accrual.accrued).raw() / 1_000, "{events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::DistributionAllocated { .. })), "{events:?}");

    // 4. A trader's win larger than the junior equity writes the notes down.
    price(&node, BTC, "100000").await;
    fill_event(&node, &trader, BTC, Side::Buy, "6", "100000").await;
    price(&node, BTC, "400000").await;
    let read = node.get("/v1/notes").await;
    let value: Fixed = read["value"].as_str().unwrap().parse().unwrap();
    assert!(value.is_positive() && value < Fixed::ONE, "{read}");
    assert_eq!(read["capacity"], "0", "{read}");
    let held = node.get(&format!("/v1/accounts/{lp_account}")).await["notes"].clone();
    let claim: Fixed = held["claim"].as_str().unwrap().parse().unwrap();
    assert_eq!(held["value"].as_str().unwrap().parse::<Fixed>().unwrap(), claim.mul(value), "{held}");

    // 5. A redemption pays after its notice at the value then, day by day so each rollover catches up.
    let queued = notes(&node, &lp, "/v1/notes/redeem", 400_000).await;
    assert_eq!(queued[0]["type"], "notes_redemption_queued", "{queued}");
    let due: Millis = queued[0]["due"].as_i64().unwrap();
    assert_eq!(due, node.clock.now_ms() + 28 * DAY_MS);
    while node.clock.now_ms() + DAY_MS < due {
        wait(&node, DAY_MS as u64).await;
    }
    assert_eq!(node.get("/v1/notes").await["queue"].as_array().unwrap().len(), 1, "nothing is paid before it is due");
    let balance = node.state.query(move |engine| engine.accounts()[&lp_account].balance).await.unwrap();
    let events = tick_at(&node, due).await;
    let paid = events.iter().find_map(|event| match event {
        Event::NotesRedeemed(paid) => Some(*paid),
        _ => None,
    });
    let paid = paid.unwrap_or_else(|| panic!("no redemption paid at its due time: {events:?}"));
    assert!(paid.value.is_positive() && paid.value < Fixed::ONE, "{paid:?}");
    assert_eq!(
        (paid.account, paid.amount, paid.paid),
        (lp_account, Fixed::from_int(400_000), paid.amount.mul(paid.value))
    );
    let after = node.state.query(move |engine| engine.accounts()[&lp_account].balance).await.unwrap();
    assert_eq!(after - balance, paid.paid);
    assert!(node.get("/v1/notes").await["queue"].as_array().unwrap().is_empty());

    // 6. The public log replays, checking every checkpoint root it holds, to the same notes and house cash.
    let replayed = replay(&node.entries()).unwrap();
    let state = |engine: &Engine| {
        let notes = engine.notes().map(|notes| (notes.holdings().clone(), notes.claims, notes.terms.clone()));
        (notes, engine.house_cash(), engine.junior_nav())
    };
    let live = node.state.query(state).await.unwrap();
    assert_eq!(state(&replayed.engine), live);

    // 7. `engine replay --micro-steps` runs every command again unit by unit, each accrual one holding a unit, to its
    //    events, digest and roots.
    crate::micro_steps::replay_scenario(&node.dir).expect("every command replays unit by unit");
}

/// Has the staking mirror pass the end of the epoch now falls in, at that time, closing every epoch due in turn; the
/// events of the close.
async fn close_epochs(node: &Node, staking: &StakingConfig, block: &mut u64) -> Vec<Event> {
    let end = staking.epoch_end(staking.epochs_elapsed(node.clock.now_ms()));
    let progress = Command::StakingProgress {
        block: next(block),
        block_hash: alloy::primitives::B256::repeat_byte(9),
        block_time: Some(end),
        named_turn: None,
    };
    wait(node, u64::try_from(end - node.clock.now_ms()).unwrap()).await;
    let mut events = node.state.submit(progress).await.unwrap();
    events.extend(node.state.submit(Command::Tick).await.unwrap());
    events
}

/// Moves the node's time to `ts` and sequences a Tick there; its events.
async fn tick_at(node: &Node, ts: Millis) -> Vec<Event> {
    node.clock.advance(Duration::from_millis(u64::try_from(ts - node.clock.now_ms()).expect("forward")));
    node.retrust().await;
    node.source.lock().unwrap().observed_at = node.clock.now_ms();
    node.state.submit(Command::Tick).await.unwrap()
}

/// Records the vote contract, stakes two stakers at 3:1, adopts a one-member rotation set and turns rotation on, so
/// votes govern, as the node mirrors them.
async fn govern(node: &Node, block: &mut u64) {
    let recorded =
        Command::Admin(AdminCommand::SetGovernance(GovernanceConfig { vote: VOTE, restriction_ttl_ms: DAY_MS }));
    let events = node.state.submit(recorded).await.unwrap();
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    for (seed, amount) in [(0xa1, 3), (0xa2, 1)] {
        let stake = Command::Stake {
            account: AccountId([seed; 20]),
            amount: TokenUnits(amount),
            block: next(block),
            chain_ref: format!("0xstake:{seed}"),
            input: None,
        };
        let events = node.state.submit(stake).await.unwrap();
        assert!(matches!(events[..], [Event::Staked { .. }]), "{events:?}");
    }
    let member = SetMember {
        candidate: AccountId([0xc1; 20]),
        admin_key: node.state.operator.address,
        admin_pq_key_id: None,
        weight: TokenUnits(1),
    };
    let adoption = RegistryRotationSet {
        set: 1,
        epoch: 1,
        effective_at: node.clock.now_ms(),
        quorum: true,
        members: vec![member],
        block: next(block),
        chain_ref: "0xset:1".into(),
        input: None,
    };
    let events = node.state.submit(Command::AdoptRotationSet(adoption)).await.unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::RotationSetAdopted { .. })), "{events:?}");
    let switch = Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: next(block),
        chain_ref: "0xrotation".into(),
        input: None,
    };
    let events = node.state.submit(switch).await.unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::RotationSwitched { .. })), "{events:?}");
}

/// A screened deposit of `amount` USD to the house with no claim, from a donor.
async fn donate(node: &Node, amount: i64) {
    let donor = AccountId([0xd0; 20]);
    let deposit = node
        .state
        .query(move |engine| {
            crate::test_support::access::funding(engine, None, Some(donor), Fixed::from_int(amount), "0xdonation")
        })
        .await
        .unwrap();
    let events = node.state.submit(deposit).await.unwrap();
    assert!(matches!(events[..], [Event::HouseCapitalMoved { .. }]), "{events:?}");
}

/// `client`'s signed notes request for `amount` USD through `path`; the events it gives.
async fn notes(node: &Node, client: &SigningKey, path: &str, amount: i64) -> Value {
    let account = eip712::address(client.verifying_key());
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    let mut request = NotesRequest { account, amount: Fixed::from_int(amount), whole: false, auth: None };
    let expires_at = node.clock.now_ms() + 60_000;
    let domain = eip712::domain(31_337, VAULT);
    let hash = if path.ends_with("subscribe") {
        notes_subscription_hash(&domain, &request, nonce, expires_at)
    } else {
        notes_redemption_hash(&domain, &request, nonce, expires_at)
    };
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(client, &hash), pq: None });
    let (status, events) = node.post(path, json!(request)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    events
}

/// Whether `events` end in a notes refusal naming `reason`.
fn rejected(events: &Value, reason: &str) -> bool {
    let last = events.as_array().and_then(|events| events.last()).cloned().unwrap_or_default();
    last["type"] == "notes_rejected" && last["reason"]["reason"].as_str().is_some_and(|text| text.contains(reason))
}

/// The next mirrored block.
fn next(block: &mut u64) -> u64 {
    *block += 1;
    *block
}

/// Initialises staking in one-day epochs from now, which the notes' coupon accrues at the end of and a subscription needs.
async fn start_staking(node: &Node) {
    let staking = StakingConfig {
        liquidity_floor: Fixed::from_int(1_000),
        epoch_ms: DAY_MS,
        start_ms: node.clock.now_ms(),
        cooldown_ms: 3 * DAY_MS,
    };
    Operator::serving(node).await.applies(node, AdminCommand::InitStaking(staking)).await;
}

/// An owner subscribes and redeems for its sub-account through the routes, signing on the sub-account's own nonce
/// and screened as itself, as the engine checks it.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_subscribes_and_redeems_for_its_sub_account_through_the_routes_screened_as_itself() {
    let mut genesis = dev_config().genesis;
    genesis.notes = Some(NoteTerms {
        coupon_bps: 500,
        tier_boosts_bps: vec![],
        coverage_bps: 30_000,
        redemption_notice_ms: 28 * DAY_MS,
        cut_notice_ms: 35 * DAY_MS,
    });
    let node = Node::start_from("senior-notes-sub-account", true, true, false, &genesis, ProtocolVersion::LATEST).await;
    start_staking(&node).await;
    let owner = key(0x93);
    let id = eip712::address(owner.verifying_key());
    node.onboard(&owner).await;
    node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(sub_accounts::factory()))).await.unwrap();
    assert_eq!(sub_accounts::open(&node, &owner, 0).await.0, StatusCode::OK);
    let sub = sub_accounts::factory().address(id, 0);
    assert_eq!(sub_accounts::transfer(&node, &owner, id, sub, "5000").await.0, StatusCode::OK);
    for (path, whole, kind) in
        [("/v1/notes/subscribe", false, "notes_subscribed"), ("/v1/notes/redeem", true, "notes_redemption_queued")]
    {
        node.forget_decisions();
        let screened = node.source.lock().unwrap().requests.len();
        let nonce = node.state.query(move |engine| engine.next_request_nonce(sub)).await.unwrap();
        let mut request = NotesRequest { account: sub, amount: Fixed::from_int(1_000), whole, auth: None };
        let expires_at = node.clock.now_ms() + 60_000;
        let hash = if whole { notes_redemption_hash } else { notes_subscription_hash };
        let digest = hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
        request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&owner, &digest), pq: None });
        let (status, events) = node.post(path, json!(request)).await;
        assert_eq!((status, events[0]["type"].as_str()), (StatusCode::OK, Some(kind)), "{events}");
        let requests = node.source.lock().unwrap().requests.clone();
        assert_eq!(requests.get(screened), Some(&json!({ "account": id, "payer": null, "peer": "127.0.0.1" })));
    }
}

/// A subscription naming `whole` is refused with a 400 before a screening request, a command or the nonce is spent,
/// and the same request without it subscribes on that nonce.
#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_naming_the_whole_claim_is_refused_before_it_spends_a_nonce() {
    let mut genesis = dev_config().genesis;
    genesis.notes = Some(NoteTerms {
        coupon_bps: 500,
        tier_boosts_bps: vec![],
        coverage_bps: 30_000,
        redemption_notice_ms: 28 * DAY_MS,
        cut_notice_ms: 35 * DAY_MS,
    });
    let node = Node::start_from("senior-notes-whole", true, true, false, &genesis, ProtocolVersion::LATEST).await;
    start_staking(&node).await;
    let client = key(0x94);
    let account = eip712::address(client.verifying_key());
    node.onboard(&client).await;
    fund(&node, &client, 5_000).await;
    node.forget_decisions();
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    let (screened, logged) = (node.source.lock().unwrap().requests.len(), node.commands());
    let signed = |whole: bool| {
        let mut request = NotesRequest { account, amount: Fixed::from_int(1_000), whole, auth: None };
        let expires_at = node.clock.now_ms() + 60_000;
        let digest = notes_subscription_hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
        request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&client, &digest), pq: None });
        json!(request)
    };
    let (status, body) = node.post("/v1/notes/subscribe", signed(true)).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("a subscription names its amount, not the whole claim"))
    );
    assert_eq!(node.source.lock().unwrap().requests.len(), screened, "no screening request");
    assert_eq!(node.commands(), logged, "no command reached the log");
    assert_eq!(node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap(), nonce);
    let (status, events) = node.post("/v1/notes/subscribe", signed(false)).await;
    assert_eq!((status, events[0]["type"].as_str()), (StatusCode::OK, Some("notes_subscribed")), "{events}");
}
