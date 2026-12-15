//! Sub-accounts on the actual vault, factory and MONKEY minter: the operator starts emissions, and an owner opens
//! two sub-accounts through the TLS API, funds one by a deposit to its address and the other by a transfer, trades
//! in both until the first is closed out while the second keeps its position, and is refused a withdrawal from a
//! sub-account. Once the MONKEY period ends, the owner alone is entitled for the first sub-account's loss and claims
//! the MONKEY from the minter. Once the node stops and the exit starts against its last posted root, the second
//! sub-account's claim is paid to its address and swept to the owner through a clone anyone deploys. A start
//! whose config pins other code than the factory or its implementation runs is refused, before the first start
//! with nothing written and after the last with the log as it was.

use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::Fixed;
use engine_core::command::{AdminCommand, OrderKind, OrderRequest, WithdrawalRequest};
use engine_core::eip712;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::event::Event;
use engine_core::sub_accounts::{OpenSubAccountRequest, SubAccountFactory, SubAccountOpened, TransferRequest};
use engine_core::types::{AccountId, Millis, Side};
use k256::ecdsa::SigningKey;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::admin;
use crate::clock::now_ms;
use crate::config::NodeConfig;
use crate::exit::{ExitSubject, exit_bundle};
use crate::sequencer::withdrawal_scenario::client::{Client, User};
use crate::sequencer::withdrawal_scenario::flows::{entries, last_seq};
use crate::sequencer::withdrawal_scenario::node::{Node, free_port, write_config};
use crate::sequencer::withdrawal_scenario::rpc::{
    Chain, approveCall, balanceOfCall, latestSeqCall, mintCall, monkeyCall,
};
use crate::sequencer::withdrawal_scenario::services::Services;
use crate::test_support::{DEV_EXIT_SCHEDULE, LOADED_WAIT};

/// How far past the emission start the scenario moves the price: past the second the node's clock may lag by.
const START_MARGIN_MS: i64 = 5_000;

sol! {
    function cloneInitCodeHash() external view returns (bytes32);
    function implementation() external view returns (address);
    function subAccountAddress(address owner, uint256 index) external view returns (address);
    function deploy(address owner, uint256 index) external returns (address);
    function owner() external view returns (address);
    function sweep(address token) external returns (uint256);
    function depositFor(address account, uint256 amount) external returns (uint256);
    function exitStartedAt() external view returns (uint64);
    function setVault(address next) external;
    function claimEmissions(address account, uint256 entitled, uint64 checkpointSeq, bytes32[] siblings) external returns (uint256);
    function emissionsStart() external view returns (uint256);
}

/// The scenario described above.
/// Error cases:
/// - any node, chain, API or balance step differs from it
pub(super) async fn sub_accounts_and_the_exit() -> anyhow::Result<()> {
    let (mut node, factory, pins) = start("sub-accounts").await?;
    let schedule = start_emissions(&node).await?;
    let owner = User::new(1)?;
    node.chain.deposit(node.chain.funder, 50, true).await?;
    node.client.wait_house_cash("50").await?;
    node.chain.deposit(owner.address(), 100, false).await?;
    node.client.declare(&owner).await?;
    node.client.wait_balance(&owner, "100").await?;
    node.client.wait_finalised(&owner).await?;
    node.client.wait_mark(100).await?;

    let mut subs = Vec::new();
    for index in 0..2 {
        let events = open(&node.client, &owner, index).await?;
        let derived = factory.address(owner.account, index);
        let opened = SubAccountOpened { account: owner.account, sub_account: derived, index };
        ensure!(events == [Event::SubAccountOpened(opened)], "opening sub-account {index}: {events:?}");
        let on_chain = subAccountAddressCall { owner: owner.address(), index: U256::from(index) };
        let predicted = node.chain.read(Address::from(factory.factory.0), on_chain).await?;
        ensure!(predicted == Address::from(derived.0), "the factory derives {predicted}, the engine {derived}");
        subs.push(derived);
    }
    let [risky, safe] = subs[..] else { unreachable!("two sub-accounts opened") };
    let owners = node.client.get(&format!("/v1/accounts/{}", owner.account)).await?;
    ensure!(owners["sub_accounts"].as_array().map(Vec::len) == Some(2), "the owner's read lists both: {owners}");

    // A deposit to the first sub-account's address is screened as the owner's and credited to it; the owner
    // moves cash from its main account to the second.
    deposit_for(&node.chain, &owner, risky, 20).await?;
    wait_balance(&node.client, risky, "20").await?;
    let events = transfer(&node.client, &owner, owner.account, safe, "30").await?;
    ensure!(matches!(events[..], [Event::FundsTransferred(_), Event::FundsReceived(_)]), "transfer: {events:?}");
    node.client.wait_balance(&owner, "70").await?;

    // The first buys at about nine times its cash, the second at under twice.
    for (account, qty) in [(risky, "1.8"), (safe, "0.5")] {
        let events = order(&node.client, &owner, account, Side::Buy, qty).await?;
        ensure!(events.iter().any(|event| matches!(event, Event::Fill(fill) if fill.account == account)), "{events:?}");
    }
    // The close-out the price makes falls in emission period 0, once it has begun by the node's clock. The stand-in
    // Roughtime servers answer to the second, so that clock may run up to a second behind this one, and a close-out
    // stamped before the start weighs in no period: the price moves `START_MARGIN_MS` past it.
    let start = schedule.start_ms + START_MARGIN_MS;
    sleep(Duration::from_millis(u64::try_from(start - now_ms()).unwrap_or(0))).await;
    node.services.set_price(92);
    node.client.wait_mark(92).await?;
    let position = |read: &Value| read["positions"]["1"]["qty"].as_str().map(str::to_owned);
    timeout(LOADED_WAIT, async {
        while position(&node.client.get(&format!("/v1/accounts/{risky}")).await?).is_some() {
            sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the first sub-account's close-out")??;
    let kept = node.client.get(&format!("/v1/accounts/{safe}")).await?;
    ensure!(position(&kept).as_deref() == Some("0.5"), "the second sub-account keeps its position: {kept}");
    node.client.wait_balance(&owner, "70").await?;

    // A withdrawal the owner signs for a sub-account never reaches the log.
    let (status, body) =
        node.client.post_raw("/v1/withdrawals", &withdrawal(&node.client, &owner, safe, "10").await?).await?;
    ensure!(status == 403, "a sub-account's withdrawal answered {status}: {body}");

    // The first sub-account's close-out lost MONKEY weight for its owner alone, which claims it from the minter.
    let claimed = claim_monkey(&node, &owner, schedule, [risky, safe]).await?;

    // A checkpoint covering the close-out reaches the vault before the node stops.
    let marked = last_seq(&node.dir.join("log"))?;
    timeout(LOADED_WAIT, async {
        while node.chain.read(node.chain.vault, latestSeqCall {}).await? < marked {
            sleep(Duration::from_millis(200)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("a checkpoint covering the close-out reaching the vault")??;
    node.stop().await?;
    let stopped = last_seq(&node.dir.join("log"))?;
    let other = Pins { implementation: B256::repeat_byte(0xab), ..pins };
    let implementation = node.chain.read(Address::from(factory.factory.0), implementationCall {}).await?;
    let named = [
        AccountId(implementation.into()).to_string(),
        pins.implementation.to_string(),
        other.implementation.to_string(),
    ];
    refused(&mut node, &factory, other, named).await?;
    ensure!(last_seq(&node.dir.join("log"))? == stopped, "a refused start on the log wrote nothing");
    let posted = node.chain.read(node.chain.vault, latestSeqCall {}).await?;
    let bundle = exit_bundle(&node.dir.join("log"), posted, ExitSubject::Account(safe))?;
    let proof = bundle.account.as_ref().and_then(|proof| proof.account.as_ref()).context("the sub-account's proof")?;
    let claim = U256::from(proof.equity().context("a valued sub-account")?.raw() / 1_000);
    ensure!(claim > U256::ZERO, "the second sub-account holds equity at the root");
    let calls: Vec<Vec<u8>> = bundle.calls.iter().map(|call| call.calldata.to_vec()).collect();
    let [start_exit, register, claim_exit] = &calls[..] else {
        panic!("start, register, and claim: {:?}", bundle.calls)
    };

    warp(&node.chain, DEV_EXIT_SCHEDULE.0).await?;
    node.chain.send(node.chain.payer, node.chain.vault, start_exit.clone()).await?;
    ensure!(node.chain.read(node.chain.vault, exitStartedAtCall {}).await? != 0, "the exit did not start");
    node.chain.send(node.chain.relayer, node.chain.vault, register.clone()).await?;
    warp(&node.chain, DEV_EXIT_SCHEDULE.1).await?;
    node.chain.send(node.chain.relayer, node.chain.vault, claim_exit.clone()).await?;
    let safe_address = Address::from(safe.0);
    ensure!(balance(&node.chain, safe_address).await? == claim, "the exit paid the sub-account's address its claim");

    // Anyone deploys the owner's clone there and sweeps it; the USDC goes to the owner alone.
    let before = balance(&node.chain, owner.address()).await?;
    let factory_address = Address::from(factory.factory.0);
    let deploy = deployCall { owner: owner.address(), index: U256::from(1) }.abi_encode();
    node.chain.send(node.chain.relayer, factory_address, deploy).await?;
    ensure!(node.chain.read(safe_address, ownerCall {}).await? == owner.address(), "the clone's owner");
    node.chain.send(node.chain.relayer, safe_address, sweepCall { token: node.chain.token }.abi_encode()).await?;
    ensure!(balance(&node.chain, owner.address()).await? == before + claim, "the sweep paid the owner the claim");
    ensure!(balance(&node.chain, safe_address).await? == U256::ZERO, "the sweep left nothing behind");
    println!(
        "PASS: sub-accounts: two opened at the factory's addresses, one funded by a deposit to its address and one \
         by a transfer, the first closed out alone, a sub-account withdrawal refused, the owner alone entitled to \
         and claiming {claimed} MONKEY base units for the first's loss, the second's exit claim of {claim} base \
         units paid to its address and swept to the owner, and a start pinning other factory or implementation code \
         refused with nothing written"
    );
    Ok(())
}

/// The runtime code hashes a config pins for the factory and its implementation.
#[derive(Clone, Copy)]
struct Pins {
    factory: B256,
    implementation: B256,
}

/// A fresh chain with the vault and `SubAccountFactory` deployed, and a node whose config names the factory and
/// pins the code it and its implementation run, started once the factory and the minter are in the final block the
/// node's start reads them at, after a start pinning other factory code is refused with nothing written; the factory,
/// and the pins.
/// Error cases:
/// - a deployment, the config, the refusal or the node's start fails
async fn start(name: &str) -> anyhow::Result<(Node, SubAccountFactory, Pins)> {
    let root = std::env::var_os("SCENARIO_LOG_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("engine-sub-accounts-{}", std::process::id())));
    let dir = root.join(name);
    std::fs::create_dir_all(&dir)?;
    let config = dir.join("node.toml");
    ensure!(!config.exists(), "scenario needs a fresh artifact directory: {}", dir.display());
    let mut chain = Chain::start(&dir).await?;
    let address = chain.deploy(chain.deployer, "SubAccountFactory.sol/SubAccountFactory.json", &[]).await?;
    let init_code_hash = chain.read(address, cloneInitCodeHashCall {}).await?;
    finalized(&chain, address, "the factory's deployment").await?;
    let factory =
        SubAccountFactory { factory: AccountId(address.into()), init_code_hash: B256::from(init_code_hash.0) };
    let implementation = chain.read(address, implementationCall {}).await?;
    let code = |at: Address| chain.request::<Bytes>("eth_getCode", json!([at, "latest"]));
    let pins =
        Pins { factory: keccak256(code(address).await?), implementation: keccak256(code(implementation).await?) };
    let domain = eip712::domain(31337, AccountId(chain.vault.into()));
    let services = Services::start(&chain.url, chain.mining.clone(), domain).await?;
    // The minter this scenario's node reads, its emission start past the two node starts below, each bounded by
    // `LOADED_WAIT`, so the start has not passed when the scenario initialises the engine's emissions at it.
    chain.deploy_minter(2 * LOADED_WAIT).await?;
    finalized(&chain, chain.minter, "the minter's deployment").await?;
    let (api, metrics) = (free_port()?, free_port()?);
    write_config(&config, &dir, api, metrics, &chain, &services, |_| Ok(()))?;
    let client = Client::new(api, chain.vault)?;
    let mut node = Node::uninitialized(dir, chain, services, client, config, metrics);
    let other = Pins { factory: B256::repeat_byte(0xab), ..pins };
    refused(
        &mut node,
        &factory,
        other,
        [factory.factory.to_string(), pins.factory.to_string(), other.factory.to_string()],
    )
    .await?;
    ensure!(entries(&node.dir.join("log")).map_or(true, |log| log.is_empty()), "a refused first start wrote nothing");
    configure(&node, &factory, pins)?;
    node.restart().await?;
    Ok((node, factory, pins))
}

/// Waits until `address` has code at the finalized block, which trails every tag the node's start reads at.
/// Error cases:
/// - a read fails, or `what` is not final within `LOADED_WAIT`
async fn finalized(chain: &Chain, address: Address, what: &str) -> anyhow::Result<()> {
    timeout(LOADED_WAIT, async {
        while chain.request::<String>("eth_getCode", json!([address, "finalized"])).await? == "0x" {
            sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await
    .with_context(|| format!("{what} reaching the finalized block"))?
}

/// Rewrites `node`'s config to name `factory` and pin `pins`.
/// Error cases:
/// - the config cannot be read or written
fn configure(node: &Node, factory: &SubAccountFactory, pins: Pins) -> anyhow::Result<()> {
    let mut cfg: toml::Table = toml::from_str(&std::fs::read_to_string(&node.config)?)?;
    let custody = cfg.get_mut("custody").and_then(toml::Value::as_table_mut).context("[custody]")?;
    let section = json!({
        "factory": factory.factory.to_string(),
        "init_code_hash": factory.init_code_hash.to_string(),
        "factory_code_hash": pins.factory.to_string(),
        "implementation_code_hash": pins.implementation.to_string(),
    });
    custody.insert("sub_accounts".into(), toml::Value::try_from(section)?);
    std::fs::write(&node.config, toml::to_string(&cfg)?)?;
    Ok(())
}

/// Starts `node` under a config naming `factory` and pinning `other` code, which it refuses under
/// `sub_account_factory_mismatch`, naming each of `named`: the contract's address, the hash of the code it runs and
/// the pinned one.
/// Error cases:
/// - the config cannot be written, the start goes on, or its refusal names other values
async fn refused(node: &mut Node, factory: &SubAccountFactory, other: Pins, named: [String; 3]) -> anyhow::Result<()> {
    configure(node, factory, other)?;
    ensure!(node.restart().await.is_err(), "a start pinning other code goes on");
    // Each start appends to the node's log, so the refusal is its last.
    let log = std::fs::read_to_string(node.dir.join("node.log"))?;
    let refusal = log.lines().rev().find(|line| line.contains("refusing to serve")).unwrap_or_default();
    ensure!(refusal.contains("sub_account_factory_mismatch"), "the start was refused for its code: {refusal:?}");
    ensure!(named.iter().all(|part| refusal.contains(part.as_str())), "the refusal names {named:?}: {refusal:?}");
    Ok(())
}

/// Has the timelock point the minter at the vault, then starts MONKEY emissions at the minter's start and period
/// budget, signed by the dev operator key through the admin route; the schedule.
/// Error cases:
/// - governance fails, the minter's start has passed, or the node refuses the schedule
async fn start_emissions(node: &Node) -> anyhow::Result<EmissionSchedule> {
    let chain = &node.chain;
    chain.govern_target(chain.minter, setVaultCall { next: chain.vault }.abi_encode()).await?;
    // The operator the node's config names, `config/anvil.toml`'s, signs as its log records it: with ECDSA alone.
    let operator = NodeConfig::load(&node.config)?.operator()?;
    let nonce = next_nonce(&node.client, operator.address).await?;
    // The minter's start, which the engine's schedule must equal, and its period budget, 1 MONKEY.
    let start_ms = Millis::try_from(chain.read(chain.minter, emissionsStartCall {}).await?)? * 1000;
    ensure!(start_ms > now_ms() + 1_000, "the minter's emission start {start_ms} passed before the scenario signed it");
    let schedule = EmissionSchedule { start_ms, period_budget: TokenUnits(10u128.pow(18)) };
    let key = SigningKey::from_slice(&[0x42; 32])?;
    let request = admin::sign(&key, &operator, AdminCommand::InitEmissions(schedule), nonce, now_ms() + 60_000);
    let events = node.client.post("/v1/admin", &request).await?;
    ensure!(events.last() == Some(&Event::AdminApplied), "starting emissions: {events:?}");
    Ok(schedule)
}

/// Waits out the first MONKEY period and a checkpoint the vault accepts past it, then checks that `owner` alone
/// is entitled, none of `subs`, and claims its whole entitlement from the minter; the MONKEY it received.
/// Error cases:
/// - the entitlement never becomes claimable, a sub-account is entitled, or the claim pays another amount
async fn claim_monkey(
    node: &Node,
    owner: &User,
    schedule: EmissionSchedule,
    subs: [AccountId; 2],
) -> anyhow::Result<U256> {
    let wait = schedule.period_end(0) - now_ms();
    sleep(Duration::from_millis(u64::try_from(wait).unwrap_or(0))).await;
    let entitled = |answer: &Value| answer["entitled"].as_str().and_then(|units| units.parse::<u128>().ok());
    let path = format!("/v1/accounts/{}/emissions", owner.account);
    // The last answer, whose accepted and newest seqs say which part never came: the vault's checkpoint past the
    // period, or the proof at it.
    let last = std::cell::RefCell::new(Value::Null);
    let proof = timeout(LOADED_WAIT, async {
        loop {
            match node.client.get(&path).await {
                Ok(answer)
                    if answer["claimable"] == json!(true) && entitled(&answer).is_some_and(|units| units > 0) =>
                {
                    return answer;
                }
                Ok(answer) => *last.borrow_mut() = answer,
                Err(error) => *last.borrow_mut() = json!({ "error": format!("{error:#}") }),
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .with_context(|| {
        let last = last.borrow();
        let field = |name: &str| last[name].to_string();
        format!(
            "the owner's entitlement becoming claimable: last answer accepted_seq {}, newest_seq {}, claimable {}, \
             entitled {}, newest_entitled {}, error {}",
            field("accepted_seq"),
            field("newest_seq"),
            field("claimable"),
            field("entitled"),
            field("newest_entitled"),
            field("error")
        )
    })?;
    let units = entitled(&proof).context("an entitlement")?;
    ensure!(units == schedule.period_budget.0, "the owner holds the whole budget: {proof}");
    // A sub-account holds no entitlement: none to prove, or a proof of nothing.
    for sub in subs {
        let (status, answer) = node.client.get_raw(&format!("/v1/accounts/{sub}/emissions")).await?;
        let none = status == 404 || (status == 200 && entitled(&answer) == Some(0));
        ensure!(none, "sub-account {sub}'s entitlement answered {status}: {answer}");
    }
    let siblings: Vec<B256> = serde_json::from_value(proof["siblings"].clone())?;
    let seq = proof["seq"].as_u64().context("the proof's seq")?;
    let call =
        claimEmissionsCall { account: owner.address(), entitled: U256::from(units), checkpointSeq: seq, siblings };
    // Anyone may claim for the owner; not the node's relayer, whose nonces its checkpoint poster owns.
    node.chain.send(node.chain.deployer, node.chain.minter, call.abi_encode()).await?;
    let token = node.chain.read(node.chain.minter, monkeyCall {}).await?;
    let received = node.chain.read(token, balanceOfCall { owner: owner.address() }).await?;
    ensure!(received == U256::from(units), "the owner received {received}, not its entitlement of {units}");
    Ok(received)
}

/// `owner`'s signed request to open its sub-account `index`.
/// Error cases:
/// - the API refuses it
async fn open(client: &Client, owner: &User, index: u8) -> anyhow::Result<Vec<Event>> {
    let nonce = next_nonce(client, owner.account).await?;
    let expires_at = now_ms() + 120_000;
    let hash = eip712::open_sub_account_hash(client.domain(), owner.account, index, nonce, expires_at);
    let request = OpenSubAccountRequest { account: owner.account, index, auth: owner.auth(&hash, nonce, expires_at) };
    client.post("/v1/sub-accounts", &request).await
}

/// `owner`'s signed transfer of `amount` from `from` to `to`.
/// Error cases:
/// - the API refuses it
async fn transfer(
    client: &Client,
    owner: &User,
    from: AccountId,
    to: AccountId,
    amount: &str,
) -> anyhow::Result<Vec<Event>> {
    let (nonce, amount) = (next_nonce(client, from).await?, amount.parse::<Fixed>()?);
    let expires_at = now_ms() + 120_000;
    let hash = eip712::transfer_hash(client.domain(), from, to, amount, nonce, expires_at);
    let request = TransferRequest { account: from, to, amount, auth: owner.auth(&hash, nonce, expires_at) };
    client.post("/v1/transfers", &request).await
}

/// `owner`'s signed market order for its sub-account `account`, at the API's mark.
/// Error cases:
/// - the API refuses it
async fn order(client: &Client, owner: &User, account: AccountId, side: Side, qty: &str) -> anyhow::Result<Vec<Event>> {
    let nonce = next_nonce(client, account).await?;
    let mut request = OrderRequest {
        account,
        client_id: nonce,
        market: 1,
        side,
        qty: qty.parse()?,
        kind: OrderKind::Market { quoted: client.mark().await?, max_slippage_bps: None },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let expires_at = now_ms() + 120_000;
    let hash = eip712::order_hash(client.domain(), &request, nonce, expires_at);
    request.auth = Some(owner.auth(&hash, nonce, expires_at));
    client.post("/v1/orders", &request).await
}

/// `owner`'s signed withdrawal of `amount` for its sub-account `account`.
/// Error cases:
/// - the nonce cannot be read
async fn withdrawal(
    client: &Client,
    owner: &User,
    account: AccountId,
    amount: &str,
) -> anyhow::Result<WithdrawalRequest> {
    let (nonce, amount) = (next_nonce(client, account).await?, amount.parse::<Fixed>()?);
    let expires_at = now_ms() + 120_000;
    let hash = eip712::withdrawal_hash(client.domain(), account, amount, nonce, expires_at);
    Ok(WithdrawalRequest { account, amount, auth: Some(owner.auth(&hash, nonce, expires_at)) })
}

/// `account`'s next request nonce.
/// Error cases:
/// - the answer is unavailable or malformed
async fn next_nonce(client: &Client, account: AccountId) -> anyhow::Result<u64> {
    client.get(&format!("/v1/accounts/{account}/nonce")).await?["next_nonce"].as_u64().context("next nonce")
}

/// Waits for `account`'s balance to read `expected`.
/// Error cases:
/// - it does not past the deadline
async fn wait_balance(client: &Client, account: AccountId, expected: &str) -> anyhow::Result<()> {
    let expected: Fixed = expected.parse()?;
    timeout(LOADED_WAIT, async {
        loop {
            if let Ok(read) = client.get(&format!("/v1/accounts/{account}")).await
                && read["balance"].as_str().and_then(|text| text.parse::<Fixed>().ok()) == Some(expected)
            {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| format!("account {account} balance did not reach {expected}"))
}

/// `owner` deposits `units` USDC for `account` through the vault's `depositFor`.
/// Error cases:
/// - funding, the allowance or the deposit fails
async fn deposit_for(chain: &Chain, owner: &User, account: AccountId, units: u64) -> anyhow::Result<()> {
    let payer = owner.address();
    let _: Value = chain.request("anvil_impersonateAccount", json!([payer])).await?;
    let _: Value = chain.request("anvil_setBalance", json!([payer, "0xde0b6b3a7640000"])).await?;
    let amount = U256::from(units) * U256::from(1_000_000);
    chain.send(chain.deployer, chain.token, mintCall { to: payer, amount }.abi_encode()).await?;
    chain.send(payer, chain.token, approveCall { spender: chain.vault, amount }.abi_encode()).await?;
    chain.send(payer, chain.vault, depositForCall { account: Address::from(account.0), amount }.abi_encode()).await?;
    Ok(())
}

/// Moves the chain's clock on by `seconds` and mines a block at it.
/// Error cases:
/// - the local RPC refuses either call
async fn warp(chain: &Chain, seconds: u64) -> anyhow::Result<()> {
    let _: Value = chain.request("evm_increaseTime", json!([seconds])).await?;
    let _: Value = chain.request("evm_mine", json!([])).await?;
    Ok(())
}

/// `holder`'s USDC balance.
/// Error cases:
/// - the read fails
async fn balance(chain: &Chain, holder: Address) -> anyhow::Result<U256> {
    chain.read(chain.token, balanceOfCall { owner: holder }).await
}
