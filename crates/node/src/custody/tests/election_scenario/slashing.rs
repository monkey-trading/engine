//! The slashing dev scenario on a local Anvil: the registry follows a stand-in vault that names a test dispute
//! contract. Holders stake and delegate to a registered member, a trader starts an unstake and rotation turns on;
//! the dispute contract slashes part of the trader's pending unstake and stake from its reservation, then the
//! member's whole self-bond, after which the member no longer qualifies. The node names the operator's ML-DSA-65 key,
//! so its log runs the latest version, and the custody watcher mirrors each `Slashed` into the real sequencer: the
//! account read and `/v1/monkey` show the lower stake, the next epoch close distributes on it, the contracts' counts
//! and running hashes read back as the definition the engine shares builds them from the events, `Staking`'s history
//! gives the trader's weight before the slash, and the log replays.

use std::sync::Arc;

use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::{Filter, Log};
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent, SolValue};
use axum::http::StatusCode;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::inputs::InputRecord;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};
use k256::ecdsa::SigningKey;

use super::chain::{Chain, delegateCall, setRotationCall, startUnstakeCall};
use super::node::Node;
use super::operator_share::{TRADER_KEY, declare, excess_of, next_epoch, round_trip};
use super::{DIGEST_B, address, monkey};
use crate::checkpoints::scenario::deploy;
use crate::sequencer::replay_path;
use crate::tee::EnclaveKey;

sol! {
    function setCustody(address vault_, address schedule_) external;
    function pqVerifier() external view returns (address);
    function name(address account, bool named) external;
    function reserve(address account, uint256 amount) external returns (uint256);
    function release(address account, uint256 amount) external;
    function slash(address account, uint256 amount, address recipient) external;
    function slashBond(address member, uint256 amount, address recipient) external returns (uint256);
    function isEligible(address candidate) external view returns (bool);
    function lockedBond(address candidate) external view returns (uint256);
    function inputCount() external view returns (uint256);
    function inputHashAt(uint256 n) external view returns (bytes32);
    function inputTimeAt(uint256 n) external view returns (uint64);
    function weightAt(address account, uint256 blockNumber) external view returns (uint256);
    event Staked(address indexed account, uint256 amount);
    event UnstakeCompleted(address indexed account, uint256 amount);
    event Slashed(address indexed account, address indexed slasher, address recipient, uint256 amount, uint256 unstaking, uint256 bond);
    event RotationChanged(bool enabled, bool electionCancelled);
    event Elected(uint64 indexed epoch, address indexed candidate, address adminKey, bytes32 release, uint64 effectiveAt);
    event OperatorInstalled(address indexed candidate, address indexed adminKey, bytes32 indexed release);
}

#[tokio::test]
#[ignore = "requires Anvil, Python 3, and compiled contracts; scripts/dev-stake-slashing.sh runs it"]
async fn dev_scenario_a_dispute_contract_slashes_stake_and_the_engine_follows() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let deployer = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let key_b = SigningKey::from_slice(&[0x56; 32]).unwrap();
    let trader_key = SigningKey::from_slice(&hex::decode(TRADER_KEY).unwrap()).unwrap();
    let enclave = Arc::new(EnclaveKey::generate());
    let mut chain = Chain::start(&enclave, &deployer).await;
    chain.hybrid_operator = true;
    let mut node = Node::start_posting_checkpoints(&chain, enclave).await;
    assert_eq!(node.query(|e| e.protocol_version()).await, ProtocolVersion::LATEST);
    let [owner, a, b, trader, recipient] =
        [chain.accounts[0], chain.accounts[2], chain.accounts[3], chain.accounts[5], chain.accounts[6]];
    let (member, client, holder) = (AccountId(b.into()), AccountId(trader.into()), AccountId(a.into()));
    assert_eq!(address(&trader_key), trader, "the trader's key is the published Anvil key");

    // 1. The house holds the floor and the trader a million, both final.
    chain.fund(None, U256::from(super::operator_share::FLOOR_UNITS)).await;
    chain.fund(Some(trader), U256::from(super::operator_share::FLOOR_UNITS)).await;
    declare(&node, &trader_key).await;
    node.wait("the deposits to credit and finalise", move |e| {
        e.accounts().get(&client).is_some_and(|account| account.unfinalised_deposits == engine_core::Fixed::ZERO)
            && e.house_cash() == engine_core::Fixed::from_int(1_000_000)
    })
    .await;

    // 2. The registry follows a stand-in vault, which names a test dispute contract: the alpha's vault names none.
    // It names the vault's ML-DSA-65 verifier, which a registration's second half is checked through.
    let verifier: Address = chain.view(chain.vault, pqVerifierCall {}).await;
    let args = (owner, verifier).abi_encode_params();
    let stand_in = deploy(&chain.provider, owner, "DisputeVaultStandIn.sol/DisputeVaultStandIn.json", &args).await;
    let dispute = deploy(&chain.provider, owner, "TestDispute.sol/TestDispute.json", &chain.staking.abi_encode()).await;
    chain.govern(vec![setCustodyCall { vault_: stand_in, schedule_: Address::ZERO }.abi_encode()]).await;
    chain.send(owner, stand_in, nameCall { account: dispute, named: true }.abi_encode()).await;

    // 3. Three holders stake and delegate to b, which registers with a 2,000 MONKEY self-bond and qualifies; the
    //    trader starts an unstake of 8,000, and rotation turns on, so the operator in office takes a fifth of a close.
    for (account, amount) in [(a, 30_000), (b, 40_000), (trader, 20_000)] {
        chain.stake(account, monkey(amount)).await;
    }
    chain.register(b, &key_b, monkey(2_000), DIGEST_B).await;
    let approval = chain.approval(b, DIGEST_B);
    chain.govern(vec![approval]).await;
    for (from, amount) in [(a, 30_000), (b, 40_000), (trader, 20_000)] {
        chain.send(from, chain.staking, delegateCall { candidate: b, amount: monkey(amount) }.abi_encode()).await;
    }
    chain.send(trader, chain.staking, startUnstakeCall { amount: monkey(8_000) }.abi_encode()).await;
    chain.govern(vec![setRotationCall { enabled: true }.abi_encode()]).await;
    node.wait("rotation to mirror on", |e| e.operator_election().rotation_enabled).await;
    assert!(chain.view(chain.registry, isEligibleCall { candidate: b }).await);

    // 4. The dispute contract reserves the trader's 20,000 and slashes 10,000 of it: the 8,000 pending, then 2,000 of
    //    the stake, from its delegation to b; it releases the rest. Then it slashes b's whole self-bond for a fault,
    //    whatever is reserved, and b no longer qualifies.
    let before = chain.provider.request::<_, alloy::primitives::U64>("eth_blockNumber", ()).await.unwrap().to::<u64>();
    chain.send(owner, dispute, reserveCall { account: trader, amount: monkey(20_000) }.abi_encode()).await;
    chain.send(owner, dispute, slashCall { account: trader, amount: monkey(10_000), recipient }.abi_encode()).await;
    chain.send(owner, dispute, releaseCall { account: trader, amount: monkey(10_000) }.abi_encode()).await;
    chain.send(owner, dispute, slashBondCall { member: b, amount: U256::MAX, recipient }.abi_encode()).await;
    assert_eq!(chain.view(chain.staking, lockedBondCall { candidate: b }).await, U256::ZERO);
    assert!(!chain.view(chain.registry, isEligibleCall { candidate: b }).await);

    // 5. The watcher mirrors both slashes: the engine's stake falls by each, and the account read and
    //    `/v1/monkey` show it.
    let slashed = |amount: u64| TokenUnits(monkey(amount).to());
    node.wait("both slashes to mirror", move |e| {
        e.staked(client) == slashed(10_000) && e.staked(member) == slashed(38_000)
    })
    .await;
    let (status, account) = node.get(&format!("/v1/accounts/{client}")).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    assert_eq!(account["staked"], serde_json::json!(slashed(10_000).to_string()), "{account}");
    // The dashboard record folds each batch behind the sequencer, so its reads catch up.
    let total = serde_json::json!(slashed(78_000).to_string());
    crate::test_support::wait_for("`/v1/monkey` to show both slashes", async {
        loop {
            let (_, monkey) = node.get("/v1/monkey").await;
            let (_, activity) = node.get("/v1/monkey/activity").await;
            let entries = activity["entries"].as_array().cloned().unwrap_or_default();
            if monkey["staking"]["total_staked"] == total
                && entries.iter().filter(|e| e["type"] == "slash").count() == 2
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;

    // 6. The trader loses to the house, and the next close shares the excess among stakes of 30,000, 38,000 and
    //    10,000 after the operator's fifth.
    round_trip(&node, &trader_key, Side::Buy, "3", "100000", "99700").await;
    let events = next_epoch(&mut node, &chain).await;
    let stakers = excess_of(&events).0 - excess_of(&events).0 / 5;
    let paid = |account: AccountId| {
        events.iter().find_map(|e| match e {
            Event::DistributionAllocated { account: to, amount, .. } if *to == account => Some(amount.0),
            _ => None,
        })
    };
    assert_eq!(paid(client), Some(stakers * 10 / 78), "{events:?}");
    assert_eq!(paid(holder), Some(stakers * 30 / 78), "{events:?}");

    // 7. Each contract's count and running hash read back as the definition builds them from its events, and the
    //    trader's weight before the slash is its stake and pending unstake then.
    for (contract, kinds) in [
        (chain.staking, vec![Staked::SIGNATURE_HASH, UnstakeCompleted::SIGNATURE_HASH, Slashed::SIGNATURE_HASH]),
        (
            chain.registry,
            vec![RotationChanged::SIGNATURE_HASH, Elected::SIGNATURE_HASH, OperatorInstalled::SIGNATURE_HASH],
        ),
    ] {
        let (count, hash, time) = recorded(&chain, contract, &kinds).await;
        assert_eq!(chain.view(contract, inputCountCall {}).await, U256::from(count));
        assert_eq!(chain.view(contract, inputHashAtCall { n: U256::from(count) }).await, hash);
        assert_eq!(chain.view(contract, inputTimeAtCall { n: U256::from(count) }).await, time);
    }
    let weight = chain.view(chain.staking, weightAtCall { account: trader, blockNumber: U256::from(before) }).await;
    assert_eq!(weight, monkey(20_000));
    let latest = chain.provider.request::<_, alloy::primitives::U64>("eth_blockNumber", ()).await.unwrap().to::<u64>();
    let weight = chain.view(chain.staking, weightAtCall { account: trader, blockNumber: U256::from(latest - 1) }).await;
    assert_eq!(weight, monkey(10_000));

    // 8. The log replays to the same stakes.
    let dir = node.dir.clone();
    let balances = node.query(|e| e.staked_balances().clone()).await;
    node.stop().await;
    let replayed = replay_path(&dir).expect("the log replays");
    assert_eq!(replayed.engine.staked_balances(), &balances);
}

/// The count, running hash and last emission time of `contract`'s events whose topic0 is one of `kinds`, built from
/// its logs as `engine_core::inputs` defines a record: each event's fields are its indexed topics then its data, as
/// every mirrored event declares its indexed fields first.
async fn recorded(chain: &Chain, contract: Address, kinds: &[B256]) -> (u64, B256, u64) {
    let filter = Filter::new().address(contract).event_signature(kinds.to_vec()).from_block(0u64);
    let logs: Vec<Log> = chain.provider.request("eth_getLogs", (filter,)).await.unwrap();
    let (mut count, mut hash, mut time) = (0, B256::ZERO, 0);
    for log in logs {
        let block = log.block_number.expect("a mined log");
        let tag = format!("{block:#x}");
        time = chain.timestamp_at(&tag).await;
        let fields: Vec<u8> =
            log.topics()[1..].iter().flat_map(|topic| topic.0).chain(log.data().data.iter().copied()).collect();
        let record = InputRecord { kind: log.topics()[0], block, time, fields: &fields };
        hash = record.chain(hash);
        count += 1;
    }
    (count, hash, time)
}
