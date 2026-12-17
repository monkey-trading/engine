//! The bond escrow dev scenario on a local Anvil: the registry follows a stand-in vault that names a test dispute
//! contract, and an escrow over that vault holds challenge bonds at #1675's interim values. A challenger's price and
//! availability bonds go into escrow; the upheld price challenge has its bond returned and is paid the struck member's
//! slashed self-bond through `Staking`, and the lost availability challenge's bond pays the publisher's gas and the
//! rest to the other winner, doubling the availability bond. A contract the vault does not name is refused, and a
//! contract the timelock adds afterwards posts.

use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolError, SolValue};
use k256::ecdsa::SigningKey;

use super::chain::{Chain, approveCall, mintCall};
use super::{DIGEST_B, monkey};
use crate::checkpoints::scenario::deploy;
use crate::tee::EnclaveKey;

sol! {
    function setCustody(address vault_, address schedule_) external;
    function pqVerifier() external view returns (address);
    function name(address account, bool named) external;
    function handNaming(address to) external;
    function challenge(uint8 kind) external returns (uint256 id, uint256 amount);
    function settle(uint256 id, uint8 outcome) external returns (uint256);
    function pay(uint256 id, address recipient, uint256 amount) external;
    function slashBond(address member, uint256 amount, address recipient) external returns (uint256);
    function claim(address recipient) external returns (uint256);
    function claimable(address recipient) external view returns (uint256);
    function bondCount() external view returns (uint256);
    function bondOf(uint8 kind) external view returns (uint256);
    function lockedBond(address candidate) external view returns (uint256);
    function balanceOf(address account) external view returns (uint256);
    error NotDisputeContract(address caller);
}

/// `BondEscrow.Kind` and `BondEscrow.Outcome`, as the ABI carries them.
const AVAILABILITY: u8 = 0;
const PRICE: u8 = 1;
const WON: u8 = 0;
const LOST: u8 = 1;

/// `amount` whole USDC in base units.
fn usdc(amount: u64) -> U256 {
    U256::from(amount) * U256::from(1_000_000u64)
}

/// The USDC `account` holds.
async fn held(chain: &Chain, account: Address) -> U256 {
    chain.view(chain.usdc, balanceOfCall { account }).await
}

#[tokio::test]
#[ignore = "requires Anvil, Python 3, and compiled contracts; scripts/dev-bond-escrow.sh runs it"]
async fn dev_scenario_a_dispute_contract_escrows_bonds_and_pays_its_winners_from_what_it_slashes() {
    let deployer = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let key_b = SigningKey::from_slice(&[0x56; 32]).unwrap();
    let mut chain = Chain::start(&EnclaveKey::generate(), &deployer).await;
    let [owner, b, challenger, prover, publisher, winner] = [
        chain.accounts[0],
        chain.accounts[3],
        chain.accounts[4],
        chain.accounts[5],
        chain.accounts[6],
        chain.accounts[7],
    ];

    // 1. The registry follows a stand-in vault, which names a test dispute contract; the escrow over that vault takes
    //    bonds of $5,000 for availability and $25,000 for price and replay, forfeits 20% of an inconclusive one, and
    //    halves a multiplier after 30 days with no loss, which it lets double up to 64 times.
    let verifier: Address = chain.view(chain.vault, pqVerifierCall {}).await;
    let args = (owner, verifier).abi_encode_params();
    let stand_in = deploy(&chain.provider, owner, "DisputeVaultStandIn.sol/DisputeVaultStandIn.json", &args).await;
    let values = (U256::from(2_000), U256::from(64), U256::from(30 * 86_400));
    let args = (chain.usdc, stand_in, usdc(5_000), usdc(25_000), usdc(25_000), values.0, values.1, values.2)
        .abi_encode_params();
    let escrow = deploy(&chain.provider, owner, "BondEscrow.sol/BondEscrow.json", &args).await;
    let args = (chain.staking, escrow).abi_encode_params();
    let dispute = deploy(&chain.provider, owner, "TestBondDispute.sol/TestBondDispute.json", &args).await;
    chain.govern(vec![setCustodyCall { vault_: stand_in, schedule_: Address::ZERO }.abi_encode()]).await;
    chain.send(owner, stand_in, nameCall { account: dispute, named: true }.abi_encode()).await;

    // 2. b stakes and registers with a 2,000 MONKEY self-bond.
    chain.stake(b, monkey(40_000)).await;
    chain.register(b, &key_b, monkey(2_000), DIGEST_B).await;
    assert_eq!(chain.view(chain.staking, lockedBondCall { candidate: b }).await, monkey(2_000));

    // 3. The challenger opens a price challenge and an availability challenge through the dispute contract, each
    //    taking the bond in force into escrow.
    chain.send(owner, chain.usdc, mintCall { to: challenger, amount: usdc(30_000) }.abi_encode()).await;
    chain.send(challenger, chain.usdc, approveCall { spender: dispute, amount: usdc(30_000) }.abi_encode()).await;
    chain.send(challenger, dispute, challengeCall { kind: PRICE }.abi_encode()).await;
    chain.send(challenger, dispute, challengeCall { kind: AVAILABILITY }.abi_encode()).await;
    assert_eq!(chain.view(escrow, bondCountCall {}).await, U256::from(2));
    assert_eq!(held(&chain, escrow).await, usdc(30_000));
    assert_eq!(held(&chain, challenger).await, U256::ZERO);
    let (price_bond, availability_bond) = (U256::from(1), U256::from(2));

    // 4. The price challenge is upheld: the dispute contract slashes b's whole self-bond to the prover through
    //    `Staking`, and returns the challenger's bond.
    chain.send(owner, dispute, slashBondCall { member: b, amount: U256::MAX, recipient: prover }.abi_encode()).await;
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: prover }).await, monkey(2_000));
    assert_eq!(chain.view(chain.staking, lockedBondCall { candidate: b }).await, U256::ZERO);
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: escrow }).await, U256::ZERO);
    chain.send(owner, dispute, settleCall { id: price_bond, outcome: WON }.abi_encode()).await;
    chain.send(prover, escrow, claimCall { recipient: challenger }.abi_encode()).await;
    assert_eq!(held(&chain, challenger).await, usdc(25_000));

    // 5. The availability challenge is lost: its bond is forfeited to the winning side, the publisher's gas and the
    //    rest to the other winner, and the availability bond doubles.
    chain.send(owner, dispute, settleCall { id: availability_bond, outcome: LOST }.abi_encode()).await;
    assert_eq!(chain.view(escrow, claimableCall { recipient: challenger }).await, U256::ZERO);
    let gas = usdc(40);
    chain.send(owner, dispute, payCall { id: availability_bond, recipient: publisher, amount: gas }.abi_encode()).await;
    let rest = usdc(5_000) - gas;
    chain.send(owner, dispute, payCall { id: availability_bond, recipient: winner, amount: rest }.abi_encode()).await;
    for (recipient, amount) in [(publisher, gas), (winner, rest)] {
        chain.send(recipient, escrow, claimCall { recipient }.abi_encode()).await;
        assert_eq!(held(&chain, recipient).await, amount);
    }
    assert_eq!(held(&chain, escrow).await, U256::ZERO, "the escrow holds nothing once every payout is claimed");
    assert_eq!(chain.view(escrow, bondOfCall { kind: AVAILABILITY }).await, usdc(10_000));
    assert_eq!(chain.view(escrow, bondOfCall { kind: PRICE }).await, usdc(25_000));

    // 6. A call from a contract the vault does not name is refused.
    let args = (chain.staking, escrow).abi_encode_params();
    let later = deploy(&chain.provider, owner, "TestBondDispute.sol/TestBondDispute.json", &args).await;
    chain.send(owner, chain.usdc, mintCall { to: challenger, amount: usdc(25_000) }.abi_encode()).await;
    chain.send(challenger, chain.usdc, approveCall { spender: later, amount: usdc(25_000) }.abi_encode()).await;
    let refusal = chain.reverted(challenger, later, challengeCall { kind: PRICE }.abi_encode()).await;
    assert_eq!(refusal.as_ref(), NotDisputeContract { caller: later }.abi_encode().as_slice());

    // 7. Naming passes to the timelock, which adds that contract after its delay, and its challenge posts.
    chain.send(owner, stand_in, handNamingCall { to: chain.governance }.abi_encode()).await;
    chain.govern_each(vec![(stand_in, nameCall { account: later, named: true }.abi_encode())]).await;
    chain.send(challenger, later, challengeCall { kind: PRICE }.abi_encode()).await;
    assert_eq!(chain.view(escrow, bondCountCall {}).await, U256::from(3));
    assert_eq!(held(&chain, escrow).await, usdc(25_000));
}
